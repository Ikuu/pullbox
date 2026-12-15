//! SQLite cache of library folders and the comics found in them.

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
const SCHEMA_VERSION: i32 = 15;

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
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        let version: i32 = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version < 1 {
            self.conn.execute_batch(
                "CREATE TABLE roots (
                     path TEXT PRIMARY KEY
                 );
                 CREATE TABLE comics (
                     path       TEXT PRIMARY KEY,
                     size       INTEGER NOT NULL,
                     modified   INTEGER NOT NULL,
                     format     TEXT NOT NULL,
                     page_count INTEGER NOT NULL,
                     has_info   INTEGER NOT NULL,
                     series     TEXT NOT NULL,
                     number     TEXT NOT NULL,
                     volume     INTEGER,
                     title      TEXT NOT NULL,
                     year       INTEGER,
                     month      INTEGER,
                     publisher  TEXT NOT NULL,
                     writer     TEXT NOT NULL
                 );",
            )?;
        }
        if version < 2 {
            // Clearing `modified` makes the next scan re-read every comic,
            // filling in the new column.
            self.conn.execute_batch(
                "ALTER TABLE comics ADD COLUMN compressed INTEGER NOT NULL DEFAULT 0;
                 UPDATE comics SET modified = 0;",
            )?;
        }
        if version < 3 {
            // The column may already exist: builds before 0.1.0 reset
            // `user_version` to 2 when they opened an upgraded database.
            if !self.has_column("comics", "added")? {
                self.conn
                    .execute_batch("ALTER TABLE comics ADD COLUMN added INTEGER NOT NULL DEFAULT 0;")?;
            }
            // The real date is unknown for comics already in the library; the
            // file's mtime is the closest guess. Zero (unscanned) is filled in
            // by the next scan.
            self.conn.execute_batch("UPDATE comics SET added = modified WHERE added = 0;")?;
        }
        if version < 4 {
            // Which issues a collected edition contains, as the user entered
            // them (e.g. "1-6"). Kept apart from `comics` so a rescan, which
            // replaces comic rows, doesn't lose them.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS collects (
                     path   TEXT PRIMARY KEY,
                     issues TEXT NOT NULL
                 );",
            )?;
        }
        if version < 5 {
            // A comic's size before it was first compressed, for the space
            // saved. Comics compressed before this table existed have none.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS original_sizes (
                     path TEXT PRIMARY KEY,
                     size INTEGER NOT NULL
                 );",
            )?;
        }
        if version < 6 && !self.has_column("roots", "kind")? {
            // What each library folder holds; existing folders hold comics.
            self.conn
                .execute_batch("ALTER TABLE roots ADD COLUMN kind TEXT NOT NULL DEFAULT 'comic';")?;
        }
        if version < 7 && !self.has_column("comics", "story_arc")? {
            // Clearing `modified` makes the next scan re-read every comic,
            // filling in the new columns.
            self.conn.execute_batch(
                "ALTER TABLE comics ADD COLUMN story_arc TEXT NOT NULL DEFAULT '';
                 ALTER TABLE comics ADD COLUMN story_arc_number TEXT NOT NULL DEFAULT '';
                 UPDATE comics SET modified = 0;",
            )?;
        }
        if version < 8 {
            // The pull list. A series is keyed by its name and volume as
            // tagged, the volume as text so "none" can be part of the key.
            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS follows (
                     series    TEXT NOT NULL,
                     volume    TEXT NOT NULL,
                     cv_volume INTEGER,
                     cv_name   TEXT NOT NULL DEFAULT '',
                     checked   INTEGER,
                     PRIMARY KEY (series, volume)
                 );
                 CREATE TABLE IF NOT EXISTS pull_issues (
                     id         INTEGER PRIMARY KEY,
                     cv_volume  INTEGER NOT NULL,
                     number     TEXT NOT NULL,
                     name       TEXT,
                     cover_date TEXT,
                     store_date TEXT,
                     url        TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS pull_issues_volume ON pull_issues (cv_volume);",
            )?;
        }
        if version < 9 {
            // Series are now followed by name alone: merge any followed
            // once per volume, keeping one row for each name.
            self.conn.execute_batch(
                "UPDATE OR IGNORE follows SET volume = '';
                 DELETE FROM follows WHERE volume <> '';",
            )?;
        }
        if version < 10 && !self.has_column("pull_issues", "image_url")? {
            // Covers for the pull list. Forgetting when series were checked
            // makes the pull list check them again when it's next opened,
            // which fills them in.
            self.conn.execute_batch(
                "ALTER TABLE pull_issues ADD COLUMN image_url TEXT NOT NULL DEFAULT '';
                 UPDATE follows SET checked = NULL;",
            )?;
        }
        if version < 11 && !self.has_column("follows", "metron_series")? {
            // What Metron says about followed series, and their issues.
            self.conn.execute_batch(
                "ALTER TABLE follows ADD COLUMN metron_series INTEGER;
                 ALTER TABLE follows ADD COLUMN metron_status TEXT NOT NULL DEFAULT '';
                 ALTER TABLE follows ADD COLUMN metron_type TEXT NOT NULL DEFAULT '';
                 ALTER TABLE follows ADD COLUMN metron_checked INTEGER;
                 CREATE TABLE IF NOT EXISTS metron_issues (
                     id            INTEGER PRIMARY KEY,
                     metron_series INTEGER NOT NULL,
                     number        TEXT NOT NULL,
                     cover_date    TEXT,
                     store_date    TEXT,
                     image_url     TEXT NOT NULL DEFAULT ''
                 );
                 CREATE INDEX IF NOT EXISTS metron_issues_series ON metron_issues (metron_series);",
            )?;
        }
        // Not only below version 12: test builds of finding bad pages
        // numbered their tables 12 too, and skipped this.
        if !self.has_column("follows", "mangaupdates_series")? {
            // Manga on the pull list: where their chapters and status come
            // from, and the chapters each source lists, by followed name.
            self.conn.execute_batch(
                "ALTER TABLE follows ADD COLUMN mangaupdates_series INTEGER;
                 ALTER TABLE follows ADD COLUMN mangaupdates_url TEXT NOT NULL DEFAULT '';
                 ALTER TABLE follows ADD COLUMN anilist_id INTEGER;
                 ALTER TABLE follows ADD COLUMN manga_cover TEXT NOT NULL DEFAULT '';
                 ALTER TABLE follows ADD COLUMN manga_status TEXT NOT NULL DEFAULT '';
                 ALTER TABLE follows ADD COLUMN manga_status_checked INTEGER;
                 CREATE TABLE IF NOT EXISTS manga_chapters (
                     series   TEXT NOT NULL,
                     source   TEXT NOT NULL,
                     number   TEXT NOT NULL,
                     released TEXT,
                     url      TEXT NOT NULL DEFAULT '',
                     note     TEXT NOT NULL DEFAULT '',
                     PRIMARY KEY (series, source, number)
                 );",
            )?;
        }
        if version < 13 && !self.has_column("metron_issues", "modified")? {
            // More from Metron: announced issues' order cutoffs and prices
            // (fetched again when Metron's record changes), which issues
            // trades collect, and where finished series ended. A trade's
            // `issues` and a series' `metron_series` are empty and 0 if
            // Metron didn't have it.
            self.conn.execute_batch(
                "ALTER TABLE metron_issues ADD COLUMN foc_date TEXT;
                 ALTER TABLE metron_issues ADD COLUMN price TEXT;
                 ALTER TABLE metron_issues ADD COLUMN modified TEXT NOT NULL DEFAULT '';
                 CREATE TABLE IF NOT EXISTS metron_collects (
                     path    TEXT PRIMARY KEY,
                     issues  TEXT NOT NULL,
                     checked INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS metron_series_ends (
                     series        TEXT PRIMARY KEY,
                     metron_series INTEGER NOT NULL,
                     status        TEXT NOT NULL DEFAULT '',
                     last_number   INTEGER,
                     checked       INTEGER NOT NULL
                 );",
            )?;
        }
        if version < 14 && !self.has_column("roots", "scanned")? {
            // Whether a library folder has been scanned since it was added:
            // only comics that turn up in one afterwards are new. Folders
            // added before this count as scanned.
            self.conn.execute_batch("ALTER TABLE roots ADD COLUMN scanned INTEGER NOT NULL DEFAULT 1;")?;
        }
        if version < 15 && !self.has_column("follows", "mangaupdates_title")? {
            // A followed manga's title on MangaUpdates, to show which series
            // its chapters come from.
            self.conn.execute_batch("ALTER TABLE follows ADD COLUMN mangaupdates_title TEXT NOT NULL DEFAULT '';")?;
        }
        // Comics that turned up since their library folder was first
        // scanned and haven't been tidied up yet. A new table only.
        self.conn.execute_batch("CREATE TABLE IF NOT EXISTS to_tidy (path TEXT PRIMARY KEY);")?;
        // Pages marked as bad, and every page's fingerprint, kept until its
        // comic changes, so finding bad pages again is quick. Created every
        // time rather than as a numbered step, as they're new tables only.
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS bad_pages (
                 id          INTEGER PRIMARY KEY,
                 fingerprint BLOB NOT NULL,
                 label       TEXT NOT NULL,
                 thumbnail   BLOB NOT NULL
             );
             CREATE TABLE IF NOT EXISTS page_fingerprints (
                 path     TEXT PRIMARY KEY,
                 size     INTEGER NOT NULL,
                 modified INTEGER NOT NULL,
                 pages    BLOB NOT NULL
             );",
        )?;
        // Never lower the version: a newer build may have upgraded the database.
        if version < SCHEMA_VERSION {
            self.conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let mut stmt = self.conn.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?;
        Ok(stmt.exists([table, column])?)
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

    // ----- collected editions -----

    /// The issues entered for collected editions, by path.
    pub fn all_collects(&self) -> Result<HashMap<PathBuf, String>> {
        let mut stmt = self.conn.prepare("SELECT path, issues FROM collects")?;
        let collects = stmt
            .query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(collects)
    }

    /// Records which issues the comic at `path` collects; empty forgets it.
    pub fn set_collects(&self, path: &Path, issues: &str) -> Result<()> {
        let path = path_str(path)?;
        if issues.trim().is_empty() {
            self.conn.execute("DELETE FROM collects WHERE path = ?1", [path])?;
        } else {
            self.conn
                .execute("INSERT OR REPLACE INTO collects (path, issues) VALUES (?1, ?2)", [path, issues.trim()])?;
        }
        Ok(())
    }

    /// Which issues each trade collects according to Metron ("1-6"), by
    /// path, with when that was looked up. Empty if Metron hadn't got it.
    pub fn metron_collects(&self) -> Result<HashMap<PathBuf, (String, i64)>> {
        let mut stmt = self.conn.prepare("SELECT path, issues, checked FROM metron_collects")?;
        let collects = stmt
            .query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), (r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(collects)
    }

    pub fn set_metron_collects(&self, path: &Path, issues: &str, checked: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO metron_collects (path, issues, checked) VALUES (?1, ?2, ?3)",
            params![path_str(path)?, issues, checked],
        )?;
        Ok(())
    }

    /// What Metron says about how each series ended, by its normalised name.
    pub fn metron_series_ends(&self) -> Result<HashMap<String, SeriesEnd>> {
        let mut stmt = self.conn.prepare("SELECT series, metron_series, status, last_number, checked FROM metron_series_ends")?;
        let ends = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    SeriesEnd {
                        metron_series: r.get::<_, i64>(1)? as u64,
                        status: r.get(2)?,
                        last_number: r.get(3)?,
                        checked: r.get(4)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ends)
    }

    pub fn set_metron_series_end(&self, series: &str, end: &SeriesEnd) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO metron_series_ends (series, metron_series, status, last_number, checked)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![series, end.metron_series as i64, end.status, end.last_number, end.checked],
        )?;
        Ok(())
    }

    /// Keeps what's recorded about a comic (collected issues, original
    /// size) when its file is renamed, e.g. `.cbr` → `.cbz`.
    pub fn move_comic_data(&self, from: &Path, to: &Path) -> Result<()> {
        for table in COMIC_DATA_TABLES {
            self.conn.execute(
                &format!("UPDATE OR REPLACE {table} SET path = ?2 WHERE path = ?1"),
                [path_str(from)?, path_str(to)?],
            )?;
        }
        Ok(())
    }

    // ----- pull list -----

    pub fn follows(&self) -> Result<Vec<Follow>> {
        let mut stmt = self.conn.prepare(
            "SELECT series, cv_volume, cv_name, checked, metron_series, metron_status, metron_type, metron_checked,
                    mangaupdates_series, mangaupdates_url, anilist_id, manga_cover, manga_status, manga_status_checked,
                    mangaupdates_title
             FROM follows ORDER BY series",
        )?;
        let follows = stmt
            .query_map([], |r| {
                Ok(Follow {
                    key: SeriesKey { series: r.get(0)? },
                    cv_volume: r.get::<_, Option<i64>>(1)?.map(|id| id as u64),
                    cv_name: r.get(2)?,
                    checked: r.get(3)?,
                    metron: MetronSeries {
                        id: r.get::<_, Option<i64>>(4)?.map(|id| id as u64),
                        status: r.get(5)?,
                        series_type: r.get(6)?,
                        checked: r.get(7)?,
                    },
                    manga: MangaSeries {
                        mangaupdates: r.get::<_, Option<i64>>(8)?.map(|id| id as u64),
                        mangaupdates_url: r.get(9)?,
                        mangaupdates_title: r.get(14)?,
                        anilist: r.get::<_, Option<i64>>(10)?.map(|id| id as u64),
                        cover: r.get(11)?,
                        status: r.get(12)?,
                        status_checked: r.get(13)?,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(follows)
    }

    pub fn follow(&self, key: &SeriesKey) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO follows (series, volume) VALUES (?1, '')",
            params![key.series],
        )?;
        Ok(())
    }

    pub fn unfollow(&self, key: &SeriesKey) -> Result<()> {
        self.conn
            .execute("DELETE FROM follows WHERE series = ?1", params![key.series])?;
        // Issues of series no longer followed aren't needed.
        self.conn
            .execute("DELETE FROM pull_issues WHERE cv_volume NOT IN (SELECT cv_volume FROM follows WHERE cv_volume IS NOT NULL)", [])?;
        self.conn.execute(
            "DELETE FROM metron_issues WHERE metron_series NOT IN (SELECT metron_series FROM follows WHERE metron_series IS NOT NULL)",
            [],
        )?;
        self.conn.execute("DELETE FROM manga_chapters WHERE series = ?1", params![key.series])?;
        Ok(())
    }

    /// Records where a followed manga's chapters and status come from.
    pub fn set_follow_manga(&self, key: &SeriesKey, manga: &MangaSeries) -> Result<()> {
        self.conn.execute(
            "UPDATE follows SET mangaupdates_series = ?2, mangaupdates_url = ?3, anilist_id = ?4, manga_cover = ?5,
                    manga_status = ?6, manga_status_checked = ?7, mangaupdates_title = ?8
             WHERE series = ?1",
            params![
                key.series,
                manga.mangaupdates.map(|id| id as i64),
                manga.mangaupdates_url,
                manga.anilist.map(|id| id as i64),
                manga.cover,
                manga.status,
                manga.status_checked,
                manga.mangaupdates_title
            ],
        )?;
        Ok(())
    }

    /// Follows a manga's chapters on the MangaUpdates series chosen for it,
    /// forgetting those of the one it had, and marks it to be checked again.
    pub fn choose_mangaupdates(&self, key: &SeriesKey, id: u64, url: &str, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE follows SET mangaupdates_series = ?2, mangaupdates_url = ?3, mangaupdates_title = ?4, checked = NULL
             WHERE series = ?1",
            params![key.series, id as i64, url, title],
        )?;
        self.conn.execute(
            "DELETE FROM manga_chapters WHERE series = ?1 AND source = ?2",
            params![key.series, crate::library::pull_list::MANGAUPDATES],
        )?;
        Ok(())
    }

    /// Replaces the chapters one source lists for a followed manga.
    pub fn save_manga_chapters(&mut self, key: &SeriesKey, source: &str, chapters: &[MangaChapter]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM manga_chapters WHERE series = ?1 AND source = ?2", params![key.series, source])?;
        {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO manga_chapters (series, source, number, released, url, note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for c in chapters {
                insert.execute(params![key.series, source, c.number, c.released, c.url, c.note])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Marks a followed series as checked at `now`.
    pub fn set_follow_checked(&self, key: &SeriesKey, now: i64) -> Result<()> {
        self.conn.execute("UPDATE follows SET checked = ?2 WHERE series = ?1", params![key.series, now])?;
        Ok(())
    }

    /// The stored chapters of each followed manga, by its name.
    pub fn manga_chapters(&self) -> Result<HashMap<String, Vec<MangaChapter>>> {
        let mut stmt = self.conn.prepare("SELECT series, source, number, released, url, note FROM manga_chapters")?;
        let mut chapters: HashMap<String, Vec<MangaChapter>> = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                MangaChapter { source: r.get(1)?, number: r.get(2)?, released: r.get(3)?, url: r.get(4)?, note: r.get(5)? },
            ))
        })?;
        for row in rows {
            let (series, chapter) = row?;
            chapters.entry(series).or_default().push(chapter);
        }
        Ok(chapters)
    }

    /// Everything fetched for the followed series.
    pub fn listings(&self) -> Result<Listings> {
        Ok(Listings { comicvine: self.pull_issues()?, metron: self.metron_issues()?, manga: self.manga_chapters()? })
    }

    /// Records which ComicVine series a followed series is.
    pub fn set_follow_volume(&self, key: &SeriesKey, cv_volume: u64, cv_name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE follows SET cv_volume = ?2, cv_name = ?3 WHERE series = ?1",
            params![key.series, cv_volume as i64, cv_name],
        )?;
        Ok(())
    }

    /// Replaces the issues stored for a ComicVine series, and marks the
    /// series following it as checked at `now`.
    pub fn save_pull_issues(&mut self, cv_volume: u64, issues: &[ListedIssue], now: i64) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM pull_issues WHERE cv_volume = ?1", [cv_volume as i64])?;
        {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO pull_issues (id, cv_volume, number, name, cover_date, store_date, url, image_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for i in issues {
                insert.execute(params![
                    i.id as i64,
                    cv_volume as i64,
                    i.issue_number,
                    i.name,
                    i.cover_date,
                    i.store_date,
                    i.site_detail_url,
                    i.cover_url().unwrap_or_default()
                ])?;
            }
        }
        tx.execute("UPDATE follows SET checked = ?2 WHERE cv_volume = ?1", params![cv_volume as i64, now])?;
        tx.commit()?;
        Ok(())
    }

    /// Records what Metron says about a followed series, at `now`.
    pub fn set_follow_metron(&self, key: &SeriesKey, metron: &MetronSeries) -> Result<()> {
        self.conn.execute(
            "UPDATE follows SET metron_series = ?2, metron_status = ?3, metron_type = ?4, metron_checked = ?5
             WHERE series = ?1",
            params![key.series, metron.id.map(|id| id as i64), metron.status, metron.series_type, metron.checked],
        )?;
        Ok(())
    }

    /// Replaces the issues stored for a Metron series.
    pub fn save_metron_issues(&mut self, series: u64, issues: &[metron::Issue]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM metron_issues WHERE metron_series = ?1", [series as i64])?;
        {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO metron_issues
                     (id, metron_series, number, cover_date, store_date, image_url, foc_date, price, modified)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for i in issues {
                insert.execute(params![
                    i.id as i64,
                    series as i64,
                    i.number,
                    i.cover_date,
                    i.store_date,
                    i.image.as_deref().unwrap_or_default(),
                    i.foc_date,
                    i.price,
                    i.modified
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The stored issues of each Metron series.
    pub fn metron_issues(&self) -> Result<HashMap<u64, Vec<metron::Issue>>> {
        let mut stmt = self.conn.prepare(
            "SELECT metron_series, id, number, cover_date, store_date, image_url, foc_date, price, modified FROM metron_issues",
        )?;
        let mut issues: HashMap<u64, Vec<metron::Issue>> = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                metron::Issue {
                    id: r.get::<_, i64>(1)? as u64,
                    number: r.get(2)?,
                    cover_date: r.get(3)?,
                    store_date: r.get(4)?,
                    image: Some(r.get::<_, String>(5)?).filter(|url| !url.is_empty()),
                    foc_date: r.get(6)?,
                    price: r.get(7)?,
                    modified: r.get(8)?,
                },
            ))
        })?;
        for row in rows {
            let (series, issue) = row?;
            issues.entry(series).or_default().push(issue);
        }
        Ok(issues)
    }

    /// The stored issues of each ComicVine series, newest first.
    pub fn pull_issues(&self) -> Result<HashMap<u64, Vec<ListedIssue>>> {
        let mut stmt = self.conn.prepare(
            "SELECT cv_volume, id, number, name, cover_date, store_date, url, image_url FROM pull_issues
             ORDER BY cover_date DESC, id DESC",
        )?;
        let mut issues: HashMap<u64, Vec<ListedIssue>> = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                ListedIssue {
                    id: r.get::<_, i64>(1)? as u64,
                    issue_number: r.get(2)?,
                    name: r.get(3)?,
                    cover_date: r.get(4)?,
                    store_date: r.get(5)?,
                    site_detail_url: r.get(6)?,
                    image: Some(r.get::<_, String>(7)?).filter(|url| !url.is_empty()).map(|small_url| Image { small_url }),
                    foc_date: None,
                    price: None,
                },
            ))
        })?;
        for row in rows {
            let (volume, issue) = row?;
            issues.entry(volume).or_default().push(issue);
        }
        Ok(issues)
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

    // ----- bad pages -----

    /// The bad page list, oldest first.
    pub fn bad_pages(&self) -> Result<Vec<BadPage>> {
        let mut stmt = self.conn.prepare("SELECT id, fingerprint, label, thumbnail FROM bad_pages ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, String>(2)?, r.get::<_, Vec<u8>>(3)?))
        })?;
        let mut pages = Vec::new();
        for row in rows {
            let (id, fingerprint, label, thumbnail) = row?;
            // Only a newer build could have written one this can't read.
            if let Some(fingerprint) = Fingerprint::from_bytes(&fingerprint) {
                pages.push(BadPage { id, fingerprint, label, thumbnail });
            }
        }
        Ok(pages)
    }

    pub fn add_bad_page(&self, page: &NewBadPage) -> Result<()> {
        self.conn.execute(
            "INSERT INTO bad_pages (fingerprint, label, thumbnail) VALUES (?1, ?2, ?3)",
            params![page.fingerprint.to_bytes().as_slice(), page.label, page.thumbnail],
        )?;
        Ok(())
    }

    pub fn remove_bad_page(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM bad_pages WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The fingerprints of a comic's pages, if they were taken of the
    /// file as it is now.
    pub fn page_fingerprints(&self, path: &Path, stamp: FileStamp) -> Result<Option<Vec<PageFingerprint>>> {
        let pages: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT pages FROM page_fingerprints WHERE path = ?1 AND size = ?2 AND modified = ?3",
                params![path_str(path)?, stamp.0 as i64, stamp.1],
                |r| r.get(0),
            )
            .optional()?;
        Ok(pages.as_deref().and_then(bad_pages::decode_pages))
    }

    pub fn set_page_fingerprints(&self, path: &Path, stamp: FileStamp, pages: &[PageFingerprint]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO page_fingerprints (path, size, modified, pages) VALUES (?1, ?2, ?3, ?4)",
            params![path_str(path)?, stamp.0 as i64, stamp.1, bad_pages::encode_pages(pages)],
        )?;
        Ok(())
    }

    // ----- tidying up -----

    /// Comics that are new since their library folder was first scanned and
    /// haven't been tidied up.
    pub fn to_tidy(&self) -> Result<HashSet<PathBuf>> {
        let mut stmt = self.conn.prepare("SELECT path FROM to_tidy")?;
        let paths = stmt.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(paths)
    }

    fn add_to_tidy(&self, paths: &[PathBuf]) -> Result<()> {
        for path in paths {
            self.conn.execute("INSERT OR IGNORE INTO to_tidy (path) VALUES (?1)", [path_str(path)?])?;
        }
        Ok(())
    }

    pub fn mark_tidied(&mut self, paths: &[PathBuf]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for path in paths {
            tx.execute("DELETE FROM to_tidy WHERE path = ?1", [path_str(path)?])?;
        }
        tx.commit()?;
        Ok(())
    }

    // ----- comics -----

    pub fn all_comics(&self) -> Result<Vec<ComicRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, size, modified, format, page_count, has_info, series, number,
                    volume, title, year, month, publisher, writer, compressed, added,
                    story_arc, story_arc_number
             FROM comics",
        )?;
        let comics = stmt
            .query_map([], record_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(comics)
    }

    /// Size/mtime of every cached comic beneath `root`.
    pub fn stamps_under(&self, root: &Path) -> Result<HashMap<PathBuf, FileStamp>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, size, modified FROM comics WHERE instr(path, ?1) = 1")?;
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
                      story_arc, story_arc_number)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         COALESCE((SELECT NULLIF(added, 0) FROM comics WHERE path = ?1), ?16),
                         ?17, ?18)",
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
