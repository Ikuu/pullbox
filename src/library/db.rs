//! SQLite cache of library folders and the comics found in them.

mod migrations;
mod collections;
mod pull_list;
mod pages;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::model::{ComicMeta, ComicRecord, LibraryKind, Root};
use super::pull_list::{Follow, Listings, MangaChapter, MangaSeries, MetronSeries, SeriesKey};
use super::series_check::SeriesEnd;
use crate::archive::Format;
use crate::bad_pages::{self, BadPage, Fingerprint, NewBadPage, PageFingerprint};
use crate::comicvine::{Image, ListedIssue};
use crate::metron;

/// Tables of extra facts about comics, keyed by path. Their rows follow a
/// comic when it's renamed and go when it leaves the library.
const COMIC_DATA_TABLES: [&str; 5] = ["collects", "original_sizes", "metron_collects", "page_fingerprints", "to_tidy"];

/// Bump when the schema changes and add a step to `migrate`.
const SCHEMA_VERSION: i32 = 16;

pub struct Database {
    conn: Connection,
}

/// Size and mtime of a cached file, used to skip unchanged files on rescan.
pub type FileStamp = (u64, i64);

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open database {}", path.display()))?;
        // WAL lets the scanner thread write while the UI reads.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        let db = Self { conn };
        let migration = db.conn.unchecked_transaction()?;
        db.migrate()?;
        migration.commit()?;
        Ok(db)
    }

    // ----- roots -----

    pub fn roots(&self) -> Result<Vec<Root>> {
        let mut stmt = self.conn.prepare("SELECT path, kind FROM roots ORDER BY path")?;
        let roots = stmt
            .query_map([], |r| {
                Ok(Root {
                    path: PathBuf::from(r.get::<_, String>(0)?),
                    kind: LibraryKind::from_key(&r.get::<_, String>(1)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(roots)
    }

    /// Adds a library folder, or changes the kind of one already added. A
    /// new one isn't scanned yet, so the comics already in it aren't new.
    pub fn add_root(&self, path: &Path, kind: LibraryKind) -> Result<()> {
        self.conn.execute(
            "INSERT INTO roots (path, kind, scanned) VALUES (?1, ?2, 0)
             ON CONFLICT (path) DO UPDATE SET kind = excluded.kind",
            [path_str(path)?, kind.key()],
        )?;
        Ok(())
    }

    /// Library folders scanned at least once since they were added.
    pub fn scanned_roots(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self.conn.prepare("SELECT path FROM roots WHERE scanned != 0")?;
        let roots = stmt.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(roots)
    }

    /// Notes that a library folder has been scanned (doing nothing if
    /// `path` isn't one).
    pub fn set_root_scanned(&self, path: &Path) -> Result<()> {
        self.conn.execute("UPDATE roots SET scanned = 1 WHERE path = ?1", [path_str(path)?])?;
        Ok(())
    }

    /// Removes a root folder and every cached comic beneath it.
    pub fn remove_root(&self, path: &Path) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let path = path_str(path)?;
        tx.execute("DELETE FROM roots WHERE path = ?1", [path])?;
        for table in std::iter::once("comics").chain(COMIC_DATA_TABLES) {
            tx.execute(&format!(
                "DELETE FROM {table} WHERE instr(path, ?1) = 1 AND NOT EXISTS
                 (SELECT 1 FROM roots r WHERE instr({table}.path, rtrim(r.path, ?2) || ?2) = 1)"
            ), [directory_prefix(path), std::path::MAIN_SEPARATOR_STR.to_owned()])?;
        }
        tx.commit()?;
        Ok(())
    }

    // ----- compression savings -----

    /// Sizes before compression, by path.
    pub fn original_sizes(&self) -> Result<HashMap<PathBuf, u64>> {
        let mut stmt = self.conn.prepare("SELECT path, size FROM original_sizes")?;
        let sizes = stmt
            .query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get::<_, i64>(1)? as u64)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(sizes)
    }

    /// Records the size of a comic about to be compressed. Compressing it
    /// again keeps the larger, earlier size.
    pub fn record_original_size(&self, path: &Path, size: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO original_sizes (path, size) VALUES (?1, ?2)
             ON CONFLICT (path) DO UPDATE SET size = MAX(size, excluded.size)",
            params![path_str(path)?, size as i64],
        )?;
        Ok(())
    }

    // ----- comics -----

    pub fn all_comics(&self) -> Result<Vec<ComicRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, size, modified, format, page_count, has_info, series, number,
                    volume, title, year, month, publisher, writer, compressed, added,
                    story_arc, story_arc_number, COALESCE(issue_format, '')
             FROM comics",
        )?;
        let comics = stmt
            .query_map([], record_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(comics)
    }

    /// Size/mtime of every cached comic beneath `root`. Comics whose Format
    /// tag hasn't been read yet have a zero mtime, so a scan reads them again.
    pub fn stamps_under(&self, root: &Path) -> Result<HashMap<PathBuf, FileStamp>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, size, IIF(issue_format IS NULL, 0, modified) FROM comics WHERE instr(path, ?1) = 1")?;
        let stamps = stmt
            .query_map([directory_prefix(path_str(root)?)], |r| {
                Ok((
                    PathBuf::from(r.get::<_, String>(0)?),
                    (r.get::<_, i64>(1)? as u64, r.get(2)?),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(stamps)
    }

    /// When the comic at `path` was added to the library, if it's known.
    pub fn added(&self, path: &Path) -> Result<Option<i64>> {
        let added = self
            .conn
            .query_row("SELECT added FROM comics WHERE path = ?1", [path_str(path)?], |r| r.get(0))
            .optional()?;
        Ok(added.filter(|&a| a > 0))
    }

    /// Inserts or updates `upserts` and deletes `removed` in one transaction.
    /// A comic already in the library keeps its original `added` time.
    #[cfg(test)]
    pub fn apply_changes(&mut self, upserts: &[ComicRecord], removed: &[PathBuf]) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::write_changes(&tx, upserts, removed)?;
        tx.commit()?;
        Ok(())
    }

    pub fn save_job(&self, old: &Path, record: &mut ComicRecord, original_size: Option<u64>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut removed = Vec::new();
        if old != record.path {
            record.added = self.added(old)?.unwrap_or(record.added);
            self.move_comic_data(old, &record.path)?;
            removed.push(old.to_owned());
        }
        if let Some(size) = original_size {
            self.record_original_size(&record.path, size)?;
        }
        Self::write_changes(&tx, std::slice::from_ref(record), &removed)?;
        tx.commit()?;
        Ok(())
    }

    pub fn save_scan(&self, records: &[ComicRecord], removed: &[PathBuf], tidy: &[PathBuf], roots: &[PathBuf]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        Self::write_changes(&tx, records, removed)?;
        self.add_to_tidy(tidy)?;
        for root in roots {
            self.set_root_scanned(root)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn write_changes(tx: &Connection, upserts: &[ComicRecord], removed: &[PathBuf]) -> Result<()> {
        {
            let mut upsert = tx.prepare(
                "INSERT OR REPLACE INTO comics
                     (path, size, modified, format, page_count, has_info, series, number,
                      volume, title, year, month, publisher, writer, compressed, added,
                      story_arc, story_arc_number, issue_format)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         COALESCE((SELECT NULLIF(added, 0) FROM comics WHERE path = ?1), ?16),
                         ?17, ?18, ?19)",
            )?;
            for c in upserts {
                let m = &c.meta;
                upsert.execute(params![
                    path_str(&c.path)?,
                    c.size as i64,
                    c.modified,
                    c.format.label(),
                    c.page_count,
                    m.has_info,
                    m.series,
                    m.number,
                    m.volume,
                    m.title,
                    m.year,
                    m.month,
                    m.publisher,
                    m.writer,
                    c.compressed,
                    c.added,
                    m.story_arc,
                    m.story_arc_number,
                    m.issue_format,
                ])?;
            }

            let mut delete = tx.prepare("DELETE FROM comics WHERE path = ?1")?;
            for path in removed {
                delete.execute([path_str(path)?])?;
                for table in COMIC_DATA_TABLES {
                    tx.execute(&format!("DELETE FROM {table} WHERE path = ?1"), [path_str(path)?])?;
                }
            }
        }
        Ok(())
    }
}

fn record_from_row(r: &Row) -> rusqlite::Result<ComicRecord> {
    let format: String = r.get(3)?;
    Ok(ComicRecord {
            search: Default::default(),
        path: PathBuf::from(r.get::<_, String>(0)?),
        size: r.get::<_, i64>(1)? as u64,
        modified: r.get(2)?,
        added: r.get(15)?,
        format: Format::from_label(&format).unwrap_or(Format::Cbz),
        page_count: r.get(4)?,
        compressed: r.get(14)?,
        meta: ComicMeta {
            has_info: r.get(5)?,
            series: r.get(6)?,
            number: r.get(7)?,
            volume: r.get(8)?,
            title: r.get(9)?,
            year: r.get(10)?,
            month: r.get(11)?,
            publisher: r.get(12)?,
            writer: r.get(13)?,
            story_arc: r.get(16)?,
            story_arc_number: r.get(17)?,
            issue_format: r.get(18)?,
        },
    })
}

/// Paths are stored as UTF-8 text; non-UTF-8 paths are rejected.
fn path_str(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("path is not valid UTF-8: {}", path.display()))
}

fn directory_prefix(dir: &str) -> String {
    let sep = std::path::MAIN_SEPARATOR;
    format!("{}{sep}", dir.trim_end_matches(sep))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::Summary;

    fn record(path: &str, added: i64) -> ComicRecord {
        let summary = Summary { format: Format::Cbz, page_count: 1, recompressible_pages: 1, comic_info: None };
        ComicRecord::from_summary(PathBuf::from(path), 1, 1, added, summary)
    }

    #[test]
    fn rolls_back_related_data_if_the_record_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        let old = Path::new("/lib/old.cbr");
        db.apply_changes(&[record("/lib/old.cbr", 1)], &[]).unwrap();
        db.set_collects(old, "1-3").unwrap();
        db.conn.execute_batch("CREATE TRIGGER fail_save BEFORE INSERT ON comics
            BEGIN SELECT RAISE(ABORT, 'test failure'); END;").unwrap();
        let mut new = record("/lib/old.cbz", 2);
        assert!(db.save_job(old, &mut new, Some(10)).is_err());
        assert_eq!(db.all_comics().unwrap()[0].path, old);
        assert_eq!(db.all_collects().unwrap()[old], "1-3");
        assert!(db.original_sizes().unwrap().is_empty());
    }

    #[test]
    fn upgrading_reads_format_tags_but_keeps_modification_times() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let mut db = Database::open(&path).unwrap();
        let mut tagged = record("/lib/tagged.cbz", 1);
        tagged.meta.has_info = true;
        tagged.meta.issue_format = "Annual".into();
        db.apply_changes(&[tagged.clone(), record("/lib/untagged.cbz", 1)], &[]).unwrap();
        assert!(db.all_comics().unwrap().iter().any(|c| c.meta.issue_format == "Annual"));

        // As 0.14.0 left it.
        db.conn.execute_batch("ALTER TABLE comics DROP COLUMN issue_format; PRAGMA user_version = 15;").unwrap();
        drop(db);
        let mut db = Database::open(&path).unwrap();
        let stamps = db.stamps_under(Path::new("/lib")).unwrap();
        assert_eq!(stamps[Path::new("/lib/tagged.cbz")], (1, 0), "to be read again");
        assert_eq!(stamps[Path::new("/lib/untagged.cbz")], (1, 1), "has no tags to read");
        assert!(db.all_comics().unwrap().iter().all(|c| c.modified == 1), "thumbnails and fingerprints still match");

        db.apply_changes(&[tagged], &[]).unwrap();
        assert_eq!(db.stamps_under(Path::new("/lib")).unwrap()[Path::new("/lib/tagged.cbz")], (1, 1));
    }

    #[test]
    fn folder_operations_respect_case_and_overlapping_roots() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        for root in ["/Books", "/books", "/books/keep"] {
            db.add_root(Path::new(root), LibraryKind::Comic).unwrap();
        }
        for path in ["/Books/a.cbz", "/books/b.cbz", "/books/keep/c.cbz"] {
            db.set_collects(Path::new(path), "1-3").unwrap();
            db.apply_changes(&[record(path, 1)], &[]).unwrap();
        }
        assert_eq!(db.stamps_under(Path::new("/Books")).unwrap().len(), 1);
        db.remove_root(Path::new("/books")).unwrap();
        assert_eq!(db.all_comics().unwrap().len(), 2);
        let collects = db.all_collects().unwrap();
        assert!(collects.contains_key(Path::new("/Books/a.cbz")));
        assert!(collects.contains_key(Path::new("/books/keep/c.cbz")));
    }

    #[test]
    fn adds_the_manga_columns_to_a_database_that_skipped_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        Database::open(&path).unwrap();
        // As a test build of finding bad pages left it: version 12, without them.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "ALTER TABLE follows DROP COLUMN mangaupdates_series;
             ALTER TABLE follows DROP COLUMN mangaupdates_url;
             ALTER TABLE follows DROP COLUMN anilist_id;
             ALTER TABLE follows DROP COLUMN manga_cover;
             ALTER TABLE follows DROP COLUMN manga_status;
             ALTER TABLE follows DROP COLUMN manga_status_checked;
             DROP TABLE manga_chapters;",
        )
        .unwrap();
        drop(conn);

        let db = Database::open(&path).unwrap();
        assert!(db.has_column("follows", "mangaupdates_series").unwrap());
        assert!(db.has_column("manga_chapters", "note").unwrap());
    }

    #[test]
    fn keeps_bad_pages_and_page_fingerprints() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("library.db")).unwrap();
        let image = image::DynamicImage::new_rgb8(30, 45);
        let fingerprint = Fingerprint::of(&image);
        let new = NewBadPage { fingerprint, label: "Saga 001.cbz, page 24".into(), thumbnail: vec![1, 2, 3] };
        db.add_bad_page(&new).unwrap();
        let pages = db.bad_pages().unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!((pages[0].fingerprint, pages[0].label.as_str(), pages[0].thumbnail.as_slice()), (fingerprint, "Saga 001.cbz, page 24", &[1u8, 2, 3][..]));
        db.remove_bad_page(pages[0].id).unwrap();
        assert!(db.bad_pages().unwrap().is_empty());

        let path = Path::new("/comics/Saga 001.cbz");
        let fingerprints = vec![PageFingerprint { name: "01.jpg".into(), fingerprint: Some(fingerprint) }];
        db.set_page_fingerprints(path, (100, 5), &fingerprints).unwrap();
        assert_eq!(db.page_fingerprints(path, (100, 5)).unwrap(), Some(fingerprints));
        assert_eq!(db.page_fingerprints(path, (101, 5)).unwrap(), None, "the comic has changed since");

        // As older builds stored them, with the time in seconds.
        let nanoseconds = 5_123_456_789;
        assert!(db.page_fingerprints(path, (100, nanoseconds)).unwrap().is_some());
        assert_eq!(db.page_fingerprints(path, (100, nanoseconds + 1_000_000_000)).unwrap(), None);
        let summary = crate::archive::Summary { format: crate::archive::Format::Cbz, page_count: 1, recompressible_pages: 0, comic_info: None };
        let mut db = db;
        db.apply_changes(&[ComicRecord::from_summary(path.to_path_buf(), 100, nanoseconds, 0, summary)], &[]).unwrap();
        let mut stamps = Vec::new();
        db.each_page_fingerprints(|path, stamp, pages| {
            stamps.push((path.to_path_buf(), stamp, pages.len()));
            true
        })
        .unwrap();
        assert_eq!(stamps, [(path.to_path_buf(), (100, nanoseconds), 1)], "with the time the library has");
    }

    #[test]
    fn removing_pages_keeps_the_fingerprints_of_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("library.db")).unwrap();
        let page = |name: &str| PageFingerprint { name: name.into(), fingerprint: Some(Fingerprint::of(&image::DynamicImage::new_rgb8(30, 45))) };
        let path = Path::new("/comics/Saga 001.cbz");
        let now = |modified, page_count| {
            let summary = crate::archive::Summary { format: crate::archive::Format::Cbz, page_count, recompressible_pages: 0, comic_info: None };
            ComicRecord::from_summary(path.to_path_buf(), 90, modified, 0, summary)
        };
        db.set_page_fingerprints(path, (100, 5), &[page("1.jpg"), page("2.jpg"), page("10.jpg")]).unwrap();

        // Not what's in the comic now: a page more than was kept, or renumbered.
        let kept = ["1.jpg", "10.jpg"].map(str::to_owned);
        db.keep_page_fingerprints((100, 5), &now(6, 3), &kept).unwrap();
        assert_eq!(db.page_fingerprints(path, (90, 6)).unwrap(), None);
        db.keep_page_fingerprints((100, 5), &now(6, 2), &["10.jpg", "1.jpg"].map(str::to_owned)).unwrap();
        assert_eq!(db.page_fingerprints(path, (90, 6)).unwrap(), None);

        db.keep_page_fingerprints((100, 5), &now(6, 2), &kept).unwrap();
        assert_eq!(db.page_fingerprints(path, (90, 6)).unwrap(), Some(vec![page("1.jpg"), page("10.jpg")]));
    }

    #[test]
    fn merges_series_followed_once_per_volume() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let db = Database::open(&path).unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO follows (series, volume, cv_volume, checked) VALUES
                     ('Absolute Batman', '3', NULL, NULL), ('Absolute Batman', '4', 42, 5), ('Robin', '', NULL, 5);
                 ALTER TABLE pull_issues DROP COLUMN image_url;",
            )
            .unwrap();
        db.conn.pragma_update(None, "user_version", 8).unwrap();
        drop(db);

        let follows = Database::open(&path).unwrap().follows().unwrap();
        let names: Vec<&str> = follows.iter().map(|f| f.key.series.as_str()).collect();
        assert_eq!(names, ["Absolute Batman", "Robin"]);
        assert!(follows.iter().all(|f| f.checked.is_none()), "checked again to fetch covers");
    }

    #[test]
    fn follows_series_and_stores_their_issues() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        let batgirl = SeriesKey { series: "Batgirl".into() };
        let robin = SeriesKey { series: "Robin".into() };
        db.follow(&batgirl).unwrap();
        db.follow(&robin).unwrap();
        db.follow(&robin).unwrap();
        db.set_follow_volume(&batgirl, 160861, "Batgirl").unwrap();

        let issue = ListedIssue {
            id: 1,
            issue_number: "25".into(),
            name: Some("Father".into()),
            cover_date: Some("2027-01-01".into()),
            store_date: None,
            site_detail_url: "https://comicvine.gamespot.com/x/4000-1/".into(),
            image: Some(Image { small_url: "https://comicvine.gamespot.com/a/uploads/scale_small/1.jpg".into() }),
            foc_date: None,
            price: None,
        };
        db.save_pull_issues(160861, std::slice::from_ref(&issue), 1000).unwrap();

        let follows = db.follows().unwrap();
        assert_eq!(follows.len(), 2);
        assert_eq!(follows[0].key, batgirl);
        assert_eq!((follows[0].cv_volume, follows[0].checked), (Some(160861), Some(1000)));
        assert_eq!(follows[1].key, robin);
        assert_eq!(db.pull_issues().unwrap()[&160861], [issue]);

        let metron = MetronSeries { id: Some(9), status: "Completed".into(), series_type: "Limited Series".into(), checked: Some(7) };
        db.set_follow_metron(&batgirl, &metron).unwrap();
        let issue = metron::Issue {
            id: 3,
            number: "6".into(),
            cover_date: Some("2027-01-01".into()),
            foc_date: Some("2026-12-07".into()),
            price: Some("$4.99".into()),
            modified: "2026-11-01T00:00:00Z".into(),
            ..metron::Issue::default()
        };
        db.save_metron_issues(9, std::slice::from_ref(&issue)).unwrap();
        assert_eq!(db.follows().unwrap()[0].metron, metron);
        assert_eq!(db.metron_issues().unwrap()[&9], [issue]);

        db.unfollow(&batgirl).unwrap();
        assert!(db.metron_issues().unwrap().is_empty(), "Metron's issues go too");
        assert_eq!(db.follows().unwrap().len(), 1);
        assert!(db.pull_issues().unwrap().is_empty(), "its issues go too");
    }

    #[test]
    fn keeps_what_metron_said_about_trades_and_series() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("library.db")).unwrap();
        let (cbr, cbz) = (Path::new("/lib/v1.cbr"), Path::new("/lib/v1.cbz"));
        db.set_metron_collects(cbr, "#1–6", 5).unwrap();
        db.move_comic_data(cbr, cbz).unwrap();
        assert_eq!(db.metron_collects().unwrap(), HashMap::from([(cbz.to_path_buf(), ("#1–6".to_owned(), 5))]));

        let end = SeriesEnd { metron_series: 9, status: "Completed".into(), last_number: Some(12), checked: 7 };
        db.set_metron_series_end("saga", &end).unwrap();
        db.set_metron_series_end("unknown", &SeriesEnd { checked: 7, ..SeriesEnd::default() }).unwrap();
        let ends = db.metron_series_ends().unwrap();
        assert_eq!(ends["saga"], end);
        assert_eq!(ends["unknown"].metron_series, 0);
    }

    #[test]
    fn reopens_a_database_whose_version_was_lowered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        Database::open(&path).unwrap().apply_changes(&[record("/lib/a.cbz", 100)], &[]).unwrap();
        // What an older build does to an upgraded database.
        Connection::open(&path).unwrap().pragma_update(None, "user_version", 2).unwrap();

        let db = Database::open(&path).unwrap();
        assert_eq!(db.added(Path::new("/lib/a.cbz")).unwrap(), Some(100));
    }

    #[test]
    fn a_chosen_mangaupdates_series_replaces_the_one_found() {
        use crate::library::pull_list::{MANGAUPDATES, MangaChapter, SUWAYOMI};
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        let key = SeriesKey { series: "Kingdom".into() };
        db.follow(&key).unwrap();
        let found = MangaSeries { mangaupdates: Some(1), mangaupdates_title: "Kingdom Hearts".into(), ..MangaSeries::default() };
        db.set_follow_manga(&key, &found).unwrap();
        db.set_follow_checked(&key, 100).unwrap();
        let chapter = |source: &str| MangaChapter {
            source: source.into(),
            number: "1".into(),
            released: None,
            url: String::new(),
            note: String::new(),
        };
        db.save_manga_chapters(&key, MANGAUPDATES, &[chapter(MANGAUPDATES)]).unwrap();
        db.save_manga_chapters(&key, SUWAYOMI, &[chapter(SUWAYOMI)]).unwrap();

        db.choose_mangaupdates(&key, 2, "https://www.mangaupdates.com/series/x/kingdom", "Kingdom").unwrap();
        let follow = &db.follows().unwrap()[0];
        assert_eq!((follow.manga.mangaupdates, follow.manga.mangaupdates_title.as_str()), (Some(2), "Kingdom"));
        assert_eq!(follow.checked, None, "to be checked again");
        // Only the old series' chapters are forgotten.
        let chapters = &db.manga_chapters().unwrap()["Kingdom"];
        assert_eq!(chapters.iter().map(|c| c.source.as_str()).collect::<Vec<_>>(), [SUWAYOMI]);
    }

    #[test]
    fn only_folders_added_since_count_as_unscanned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let db = Database::open(&path).unwrap();
        db.add_root(Path::new("/lib/old"), LibraryKind::Comic).unwrap();
        // As a database from before folders remembered being scanned.
        db.conn.execute_batch("ALTER TABLE roots DROP COLUMN scanned;").unwrap();
        db.conn.pragma_update(None, "user_version", 13).unwrap();
        drop(db);

        let db = Database::open(&path).unwrap();
        db.add_root(Path::new("/lib/new"), LibraryKind::Comic).unwrap();
        assert_eq!(db.scanned_roots().unwrap(), [PathBuf::from("/lib/old")]);
        db.set_root_scanned(Path::new("/lib/new")).unwrap();
        // Changing its kind doesn't make it new again.
        db.add_root(Path::new("/lib/new"), LibraryKind::Manga).unwrap();
        assert_eq!(db.scanned_roots().unwrap().len(), 2);
    }

    #[test]
    fn comics_to_tidy_follow_renames_and_go_with_removals() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        let (a, b, c) = (PathBuf::from("/lib/a.cbr"), PathBuf::from("/lib/b.cbz"), PathBuf::from("/lib/c.cbz"));
        db.apply_changes(&[record("/lib/a.cbr", 1), record("/lib/b.cbz", 1), record("/lib/c.cbz", 1)], &[]).unwrap();
        db.add_to_tidy(&[a.clone(), b.clone(), c.clone()]).unwrap();

        db.move_comic_data(&a, Path::new("/lib/a.cbz")).unwrap();
        db.apply_changes(&[record("/lib/a.cbz", 1)], &[a]).unwrap();
        db.apply_changes(&[], &[b]).unwrap();
        db.mark_tidied(&[c]).unwrap();
        assert_eq!(db.to_tidy().unwrap(), HashSet::from([PathBuf::from("/lib/a.cbz")]));
    }

    #[test]
    fn roots_remember_their_kind() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("library.db")).unwrap();
        db.add_root(Path::new("/lib/comics"), LibraryKind::Comic).unwrap();
        db.add_root(Path::new("/lib/manga"), LibraryKind::Comic).unwrap();
        db.add_root(Path::new("/lib/manga"), LibraryKind::Manga).unwrap();
        let kinds: Vec<LibraryKind> = db.roots().unwrap().into_iter().map(|r| r.kind).collect();
        assert_eq!(kinds, [LibraryKind::Comic, LibraryKind::Manga]);
    }

    #[test]
    fn rewriting_a_comic_keeps_its_added_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        db.apply_changes(&[record("/lib/a.cbz", 100)], &[]).unwrap();
        db.apply_changes(&[record("/lib/a.cbz", 500)], &[]).unwrap();
        assert_eq!(db.added(Path::new("/lib/a.cbz")).unwrap(), Some(100));
        assert_eq!(db.all_comics().unwrap()[0].added, 100);
    }

    #[test]
    fn collected_issues_follow_renames_and_go_with_removals() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        let (cbr, cbz) = (Path::new("/lib/v1.cbr"), Path::new("/lib/v1.cbz"));
        db.set_collects(cbr, " 1-6 ").unwrap();
        db.move_comic_data(cbr, cbz).unwrap();
        assert_eq!(db.all_collects().unwrap().get(cbz).map(String::as_str), Some("1-6"));

        db.apply_changes(&[], &[cbz.to_path_buf()]).unwrap();
        assert!(db.all_collects().unwrap().is_empty());

        db.set_collects(cbz, "1-6").unwrap();
        db.set_collects(cbz, "").unwrap();
        assert!(db.all_collects().unwrap().is_empty());
    }

    #[test]
    fn original_sizes_keep_the_first_compression() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open(&dir.path().join("library.db")).unwrap();
        let (cbr, cbz) = (Path::new("/lib/a.cbr"), Path::new("/lib/a.cbz"));
        db.record_original_size(cbr, 100).unwrap();
        db.move_comic_data(cbr, cbz).unwrap();
        db.record_original_size(cbz, 60).unwrap();
        assert_eq!(db.original_sizes().unwrap().get(cbz), Some(&100));

        db.apply_changes(&[], &[cbz.to_path_buf()]).unwrap();
        assert!(db.original_sizes().unwrap().is_empty());
    }
}
