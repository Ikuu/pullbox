use super::*;

impl Database {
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
}
