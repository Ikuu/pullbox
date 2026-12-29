//! In-memory representation of a comic in the library.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

use crate::archive::{self, Format, Summary};
use crate::util::lower_ext;

/// What a library folder holds. Decides where its comics are looked up and
/// how they're tagged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibraryKind {
    #[default]
    Comic,
    Manga,
}

impl LibraryKind {
    pub const ALL: [LibraryKind; 2] = [LibraryKind::Comic, LibraryKind::Manga];

    pub fn label(self) -> &'static str {
        match self {
            LibraryKind::Comic => "Comics",
            LibraryKind::Manga => "Manga",
        }
    }

    /// How the kind is stored in the database.
    pub fn key(self) -> &'static str {
        match self {
            LibraryKind::Comic => "comic",
            LibraryKind::Manga => "manga",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "manga" => LibraryKind::Manga,
            _ => LibraryKind::Comic,
        }
    }

    /// Where comics of this kind are looked up.
    pub fn lookup_source(self) -> &'static str {
        match self {
            LibraryKind::Comic => "ComicVine",
            LibraryKind::Manga => "AniList",
        }
    }

    /// A first guess for a newly added folder, from its name.
    pub fn guess(folder: &Path) -> Self {
        let name = folder.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if name.contains("manga") { LibraryKind::Manga } else { LibraryKind::Comic }
    }
}

/// A folder the user added to the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Root {
    pub path: PathBuf,
    pub kind: LibraryKind,
}

/// The kind of the library folder holding `path`. Roots can be nested; the
/// innermost wins.
pub fn kind_of(roots: &[Root], path: &Path) -> LibraryKind {
    roots
        .iter()
        .filter(|r| path.starts_with(&r.path))
        .max_by_key(|r| r.path.components().count())
        .map_or(LibraryKind::Comic, |r| r.kind)
}

/// One comic file plus the metadata fields shown in the library view.
#[derive(Clone, Debug)]
pub struct ComicRecord {
    pub(crate) search: std::sync::OnceLock<std::sync::Arc<str>>,
    pub path: PathBuf,
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch; used to detect changes.
    pub modified: i64,
    /// When the comic first appeared in the library, in seconds since the Unix
    /// epoch. Kept when the file is later rewritten (edited, compressed, …).
    pub added: i64,
    pub format: Format,
    pub page_count: u32,
    /// No pages left that AVIF compression would re-encode.
    pub compressed: bool,
    pub meta: ComicMeta,
}

/// The subset of ComicInfo fields indexed by the library.
#[derive(Clone, Debug, Default)]
pub struct ComicMeta {
    pub has_info: bool,
    pub series: String,
    pub number: String,
    pub volume: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub month: Option<i32>,
    pub publisher: String,
    pub writer: String,
    pub story_arc: String,
    /// The comic's place in its story arc.
    pub story_arc_number: String,
    /// The Format tag, e.g. "Annual" or "TPB". Not the file's format.
    pub issue_format: String,
}

/// A comic whose number isn't an issue number of the series it's tagged with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edition {
    Annual,
    Omnibus,
}

impl Edition {
    fn label(self) -> &'static str {
        match self {
            Edition::Annual => "Annual",
            Edition::Omnibus => "Omnibus",
        }
    }
}

impl ComicMeta {
    /// Whether the Format tag says it's an annual or an omnibus, so its #1
    /// isn't the series' #1. Not for a series that is itself one, such as
    /// "Batman Annual": its numbers are its own.
    pub fn edition(&self) -> Option<Edition> {
        [Edition::Annual, Edition::Omnibus]
            .into_iter()
            .find(|e| has_word(&self.issue_format, e.label()))
            .filter(|e| !has_word(&self.series, e.label()))
    }

    /// Its number for captions: "#7", "Annual #1", or empty if it has none.
    pub fn number_label(&self) -> String {
        let number = self.number.trim();
        match self.edition() {
            Some(edition) if number.is_empty() => edition.label().to_owned(),
            // "Annual 2026" says so already.
            Some(edition) if has_word(number, edition.label()) => number.to_owned(),
            Some(edition) => format!("{} #{number}", edition.label()),
            None if number.is_empty() => String::new(),
            None => format!("#{number}"),
        }
    }
}

fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case(word))
}

impl ComicRecord {
    /// Reads a comic's current state from disk.
    pub fn load(path: &Path) -> Result<Self> {
        let meta = std::fs::metadata(path)?;
        let (size, modified) = file_stamp(&meta);
        let summary = archive::read_summary(path)?;
        Ok(Self::from_summary(path.to_path_buf(), size, modified, added_time(&meta), summary))
    }

    pub fn from_summary(path: PathBuf, size: u64, modified: i64, added: i64, summary: Summary) -> Self {
        let meta = match &summary.comic_info {
            Some(info) => {
                let text = |name| info.get(name).unwrap_or_default().to_owned();
                ComicMeta {
                    has_info: true,
                    series: text("Series"),
                    number: text("Number"),
                    volume: info.get_i32("Volume"),
                    title: text("Title"),
                    year: info.get_i32("Year"),
                    month: info.get_i32("Month"),
                    publisher: text("Publisher"),
                    writer: text("Writer"),
                    story_arc: text("StoryArc"),
                    story_arc_number: text("StoryArcNumber"),
                    issue_format: text("Format"),
                }
            }
            None => ComicMeta::default(),
        };

        Self {
            search: Default::default(),
            path,
            size,
            modified,
            added,
            format: summary.format,
            page_count: summary.page_count,
            compressed: summary.page_count > 0 && summary.recompressible_pages == 0,
            meta,
        }
    }

    pub fn display_name(&self) -> std::borrow::Cow<'_, str> {
        self.path.file_name().unwrap_or_default().to_string_lossy()
    }

    pub fn file_name(&self) -> String {
        self.display_name().into_owned()
    }

    /// Whether converting to CBZ would change anything (RAR content or a
    /// non-`.cbz` extension).
    pub fn needs_cbz_conversion(&self) -> bool {
        self.format == Format::Cbr || lower_ext(&self.path) != "cbz"
    }

    /// Short name for captions: `Series #Number`, `Series Annual #Number`, or
    /// the file name without extension.
    pub fn display_title(&self) -> String {
        let m = &self.meta;
        let number = m.number_label();
        match (m.series.is_empty(), number.is_empty()) {
            (false, false) => format!("{} {number}", m.series),
            (false, true) => m.series.clone(),
            _ => self
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    pub fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new(""))
    }

    /// Case-insensitive match against the fields a user is likely to search.
    pub fn matches(&self, needle_lower: &str) -> bool {
        // Records are replaced on edits. Cache one string only after the first search.
        self.search.get_or_init(|| {
            let m = &self.meta;
            let fields: [&str; 6] = [&self.display_name(), &m.series, &m.title, &m.publisher, &m.writer, &m.story_arc];
            fields.join("\0").to_lowercase().into()
        }).contains(needle_lower)
    }
}

/// Size and modification time (nanoseconds since the Unix epoch) of a file.
pub fn file_stamp(meta: &Metadata) -> (u64, i64) {
    let modified = meta.modified().ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok()).unwrap_or_default();
    (meta.len(), modified)
}

/// Best guess at when a file was put in the library: its creation time, or
/// its modification time where the filesystem doesn't record creation.
/// (Copies often keep the original mtime, so creation time is preferred.)
pub fn added_time(meta: &Metadata) -> i64 {
    match epoch_secs(meta.created()) {
        0 => epoch_secs(meta.modified()),
        created => created,
    }
}

fn epoch_secs(time: std::io::Result<SystemTime>) -> i64 {
    time.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_unicode_and_keeps_field_boundaries() {
        let mut record = ComicRecord::from_summary("foo.cbz".into(), 1, 1, 1,
            crate::archive::Summary { format: Format::Cbz, page_count: 1, recompressible_pages: 0, comic_info: None });
        record.meta.series = "Étoile".into();
        record.meta.title = "Blue".into();
        assert!(record.matches("étoile"));
        assert!(record.matches("blue"));
        assert!(record.matches("foo"));
        assert!(!record.matches("étoileblue"));
    }

    #[test]
    fn annuals_and_omnibuses_are_numbered_apart_from_their_series() {
        let meta = |series: &str, number: &str, format: &str| ComicMeta {
            series: series.into(),
            number: number.into(),
            issue_format: format.into(),
            ..ComicMeta::default()
        };
        let label = |series, number, format| meta(series, number, format).number_label();
        assert_eq!(meta("Batman", "1", "annual").edition(), Some(Edition::Annual));
        assert_eq!(meta("Immortal Hulk", "1", "Omnibus HC").edition(), Some(Edition::Omnibus));
        assert_eq!(meta("Batman", "1", "Limited Series").edition(), None);
        assert_eq!(meta("Batman Annual", "1", "Annual").edition(), None, "its numbers are its own");

        assert_eq!(label("Batman", "7", ""), "#7");
        assert_eq!(label("Batman", "", ""), "");
        assert_eq!(label("Batman", "1", "Annual"), "Annual #1");
        assert_eq!(label("Batman", "", "Annual"), "Annual");
        assert_eq!(label("Batman", "Annual 2026", "Annual"), "Annual 2026");
        assert_eq!(label("Batman Annual", "1", "Annual"), "#1");
    }

    #[test]
    fn distinguishes_same_size_updates_within_a_second() {
        let file = tempfile::tempfile().unwrap();
        let stamp = |millis| {
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(millis)).unwrap();
            file_stamp(&file.metadata().unwrap())
        };
        assert_ne!(stamp(1100), stamp(1800));
    }

    #[test]
    fn the_innermost_library_folder_decides_the_kind() {
        let root = |path: &str, kind| Root { path: PathBuf::from(path), kind };
        let roots = [root("/lib", LibraryKind::Comic), root("/lib/manga", LibraryKind::Manga)];
        assert_eq!(kind_of(&roots, Path::new("/lib/manga/Berserk/v01.cbz")), LibraryKind::Manga);
        assert_eq!(kind_of(&roots, Path::new("/lib/Saga/001.cbz")), LibraryKind::Comic);
        assert_eq!(kind_of(&roots, Path::new("/elsewhere/a.cbz")), LibraryKind::Comic);
        assert_eq!(LibraryKind::guess(Path::new("/media/Manga Collection")), LibraryKind::Manga);
    }
}
