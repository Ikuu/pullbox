use super::*;

impl Database {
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

    pub(super) fn add_to_tidy(&self, paths: &[PathBuf]) -> Result<()> {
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
}
