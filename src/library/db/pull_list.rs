use super::*;

impl Database {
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
}
