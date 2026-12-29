use super::*;

impl Database {
    pub(super) fn migrate(&self) -> Result<()> {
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
        if version < 16 && !self.has_column("comics", "issue_format")? {
            // The Format tag, NULL until it's been read: the next scan reads
            // those comics again. `modified` is left alone, as thumbnails
            // and fingerprints go by it.
            self.conn.execute_batch(
                "ALTER TABLE comics ADD COLUMN issue_format TEXT;
                 UPDATE comics SET issue_format = '' WHERE has_info = 0;",
            )?;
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

    pub(super) fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let mut stmt = self.conn.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?;
        Ok(stmt.exists([table, column])?)
    }
}
