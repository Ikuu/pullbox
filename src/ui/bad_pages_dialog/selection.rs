use super::*;

impl BadPagesDialog {
    pub(super) fn comic_order(&self, a: usize, b: usize) -> std::cmp::Ordering {
        natural_cmp(&self.comics[a].to_string_lossy(), &self.comics[b].to_string_lossy())
    }

    /// The pages of comic `i` that look like bad pages.
    pub(super) fn find(&self, i: usize) -> Option<Finding> {
        let scanned = self.scanned.get(&i)?;
        let pages: Vec<(usize, i64)> = scanned
            .pages
            .iter()
            .enumerate()
            .filter_map(|(n, page)| {
                let bad = bad_pages::best_match(&self.known, page.fingerprint.as_ref()?)?;
                Some((n, bad.id))
            })
            .collect();
        (!pages.is_empty()).then_some(Finding { comic: i, pages })
    }

    pub(super) fn refind(&mut self) {
        let mut findings: Vec<Finding> = self.scanned.keys().filter_map(|&i| self.find(i)).collect();
        findings.sort_by(|a, b| self.comic_order(a.comic, b.comic));
        self.findings = findings;
    }

    /// Findings that aren't having their bad pages removed.
    pub(super) fn visible(&self) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(|f| !self.removing.contains(&self.comics[f.comic]))
    }

    /// Whether page `n` of a comic found to have bad pages is to be removed.
    pub(super) fn ticked(&self, finding: &Finding, n: usize) -> bool {
        let Some(scanned) = self.scanned.get(&finding.comic) else { return false };
        !self.unticked.contains(&(self.comics[finding.comic].clone(), scanned.pages[n].name.clone()))
    }

    /// The bad pages comic `i`'s pages look like, by page name.
    pub(super) fn matches(&self, i: usize) -> HashMap<&str, i64> {
        let (Some(scanned), Some(finding)) = (self.scanned.get(&i), self.findings.iter().find(|f| f.comic == i)) else {
            return HashMap::new();
        };
        finding.pages.iter().map(|&(n, id)| (scanned.pages[n].name.as_str(), id)).collect()
    }

    /// The names of comic `i`'s pages, if they're known.
    pub(super) fn page_names(&self, i: usize) -> Option<Vec<&str>> {
        match (self.scanned.get(&i), self.names.get(&i)) {
            (Some(scanned), _) => Some(scanned.pages.iter().map(|p| p.name.as_str()).collect()),
            (None, Some(Ok((_, names)))) => Some(names.iter().map(String::as_str).collect()),
            _ => None,
        }
    }

    /// The pages of comic `i` to be removed: those that look like bad pages,
    /// unless unticked, and those the user added.
    pub(super) fn to_remove(&self, i: usize) -> HashSet<&str> {
        let path = &self.comics[i];
        let matches = self.matches(i);
        let mut pages: HashSet<&str> =
            matches.keys().copied().filter(|name| !self.unticked.contains(&(path.clone(), (*name).to_owned()))).collect();
        pages.extend(self.added.iter().filter(|(p, _)| p == path).map(|(_, name)| name.as_str()));
        pages
    }

    /// Removes or keeps page `name` of comic `i`.
    pub(super) fn set_removed(&mut self, i: usize, name: &str, remove: bool) {
        let matched = self.matches(i).contains_key(name);
        let key = (self.comics[i].clone(), name.to_owned());
        if remove {
            self.unticked.remove(&key);
            if !matched {
                self.added.insert(key);
            }
        } else {
            self.added.remove(&key);
            if matched {
                self.unticked.insert(key);
            }
        }
    }

    /// The pages comic `i` keeps once its pages to be removed are; empty if
    /// every page would go, or its pages aren't known.
    pub(super) fn kept(&self, i: usize) -> Vec<String> {
        let Some(names) = self.page_names(i) else { return Vec::new() };
        let remove = self.to_remove(i);
        names.into_iter().filter(|name| !remove.contains(name)).map(str::to_owned).collect()
    }

    /// The comics to rewrite and the pages each keeps: those with a page to
    /// remove, unless every page would go.
    pub(super) fn removals(&self) -> Vec<(PathBuf, (FileStamp, Vec<String>))> {
        self.order
            .iter()
            .filter(|&&i| !self.removing.contains(&self.comics[i]) && !self.to_remove(i).is_empty())
            .filter_map(|&i| {
                let stamp = self.names.get(&i).and_then(|r| r.as_ref().ok()).map(|v| v.0)
                    .or_else(|| self.scanned.get(&i).map(|s| s.stamp))?;
                Some((self.comics[i].clone(), (stamp, self.kept(i))))
            })
            .filter(|(_, (_, kept))| !kept.is_empty())
            .collect()
    }
}
