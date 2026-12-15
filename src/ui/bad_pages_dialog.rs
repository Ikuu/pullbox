//! The Find Bad Pages window: looks through comics for pages that look like
//! ones on the bad page list (scanner credits, adverts), and keeps the list.
//! It isn't modal, so comics it lists can be opened in the library while it
//! stays up. Every page found is ticked; untick one that isn't really bad
//! to keep it.
//!
//! Tidy Up uses it too, for just the comics being tidied, shown as a review
//! instead: every comic is listed, and the one picked shows all its pages,
//! with those that look like bad pages marked to be removed. Any page can
//! be removed or kept, and marked as bad to look for it in the others too.
//!
//! Every page has to be decoded to be fingerprinted, which takes a while, so
//! fingerprints are kept in the library database until their comic changes.
//! Checking again, or after adding to the list, only reads new comics.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use egui::{RichText, Sense, Vec2, vec2};
use rayon::prelude::*;

use super::page_tiles::{self, Marked, PageImages, PagePicks, TILE_GAP, TileLook};
use super::widgets::{loading, section, window_header};
use crate::archive::{self, Format};
use crate::bad_pages::{self, BadPage, NewBadPage, PageFingerprint};
use crate::library::{ComicRecord, Database, FileStamp, file_stamp};
use crate::theme;
use crate::util::natural_cmp;

/// Most comics fingerprinted at once. Decoding pages is the slow part, but
/// the library is often on a network share, where many reads just queue up.
const MAX_PARALLEL: usize = 8;

/// A bad page's picture in the list, and beside each page found.
const LIST_TILE: egui::Vec2 = vec2(60.0, 90.0);
const MATCH_TILE: egui::Vec2 = vec2(20.0, 30.0);

/// Tidy Up's review: the width of the list of comics, and most the preview
/// of a page takes.
const REVIEW_LIST_WIDTH: f32 = 240.0;
const REVIEW_PREVIEW_WIDTH: f32 = 300.0;

pub enum BadPagesOutcome {
    Close,
    /// Select this comic in the library.
    Show(PathBuf),
    /// Open the page editor, with the bad pages it finds removed.
    EditPages(PathBuf),
    /// Rewrite these comics keeping only these pages.
    Remove(Vec<(PathBuf, (FileStamp, Vec<String>))>),
    /// Tidy Up: go on without removing anything.
    Continue,
    /// Take this page off the bad page list.
    Forget(i64),
    /// Add these pages to the bad page list. `errors` says which pages
    /// couldn't be added, and why.
    MarkBad { pages: Vec<NewBadPage>, errors: Vec<String> },
}

struct Scanned {
    stamp: FileStamp,
    pages: Vec<PageFingerprint>,
}

/// A comic with pages that look like bad pages.
struct Finding {
    /// Index into `comics`.
    comic: usize,
    /// Index into the comic's pages, and the bad page it looks like.
    pages: Vec<(usize, i64)>,
}

struct Run {
    results: Receiver<(usize, Result<Scanned, String>)>,
    stop: Arc<AtomicBool>,
}

pub struct BadPagesDialog {
    /// What's being checked, e.g. "the whole library".
    scope: String,
    /// The CBZs being checked.
    comics: Vec<PathBuf>,
    /// CBRs left out: their pages can't be removed.
    cbr_count: usize,
    db_path: PathBuf,
    known: Vec<BadPage>,
    /// Pictures of the bad pages, by ID; `None` if one can't be shown.
    pictures: HashMap<i64, Option<egui::TextureHandle>>,
    scanned: HashMap<usize, Scanned>,
    findings: Vec<Finding>,
    /// Comics that couldn't be read.
    errors: Vec<(PathBuf, String)>,
    checked: usize,
    run: Option<Run>,
    stopped: bool,
    /// Comics having their bad pages removed: no longer listed.
    removing: HashSet<PathBuf>,
    /// Pages found that the user says aren't bad, by comic and page name.
    unticked: HashSet<(PathBuf, String)>,
    /// Pages that don't look like bad pages that the user removes, by comic
    /// and page name. Only in Tidy Up's review.
    added: HashSet<(PathBuf, String)>,
    /// Indices into `comics`, in file name order.
    order: Vec<usize>,
    /// The pages of comics opened in the review, or why they couldn't be read.
    names: HashMap<usize, Result<(FileStamp, Vec<String>), String>>,
    /// The comic open in the review.
    review: Option<Review>,
    /// The user picked the comic open in the review, rather than it being
    /// the first found to have bad pages.
    picked_comic: bool,
    /// Pages being read to add to the bad page list.
    marking: usize,
    marked: (Sender<Marked>, Receiver<Marked>),
    marked_pages: Vec<NewBadPage>,
    marked_errors: Vec<String>,
}

/// A comic open in Tidy Up's review, its pages shown as thumbnails.
struct Review {
    comic: usize,
    /// `None` if its pages couldn't be read.
    images: Option<PageImages>,
    picks: PagePicks,
}

impl Drop for BadPagesDialog {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            run.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl BadPagesDialog {
    /// Looks for bad pages in `comics`; `scope` says what they are, e.g.
    /// "the whole library". Tidy Up shows it with [`Self::review`].
    pub fn new(scope: String, comics: Vec<(PathBuf, Format)>, known: Vec<BadPage>, db_path: PathBuf, ctx: &egui::Context) -> Self {
        let cbr_count = comics.iter().filter(|(_, format)| *format == Format::Cbr).count();
        let comics: Vec<PathBuf> = comics.into_iter().filter(|(_, format)| *format == Format::Cbz).map(|(path, _)| path).collect();
        let mut order: Vec<usize> = (0..comics.len()).collect();
        order.sort_by(|&a, &b| natural_cmp(&file_name(&comics[a]), &file_name(&comics[b])));
        let mut dialog = Self {
            scope,
            comics,
            cbr_count,
            db_path,
            known,
            pictures: HashMap::new(),
            scanned: HashMap::new(),
            findings: Vec::new(),
            errors: Vec::new(),
            checked: 0,
            run: None,
            stopped: false,
            removing: HashSet::new(),
            unticked: HashSet::new(),
            added: HashSet::new(),
            order,
            names: HashMap::new(),
            review: None,
            picked_comic: false,
            marking: 0,
            marked: channel(),
            marked_pages: Vec::new(),
            marked_errors: Vec::new(),
        };
        if !dialog.known.is_empty() {
            dialog.start(ctx);
        }
        dialog
    }

    fn start(&mut self, ctx: &egui::Context) {
        if let Some(run) = &self.run {
            run.stop.store(true, Ordering::Relaxed);
        }
        self.scanned.clear();
        self.findings.clear();
        self.errors.clear();
        self.removing.clear();
        self.checked = 0;
        self.stopped = false;

        let (tx, results) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (paths, db_path, ctx, halt) = (self.comics.clone(), self.db_path.clone(), ctx.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            // Without the database, every comic is just read again.
            let db = Database::open(&db_path).ok().map(Mutex::new);
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(MAX_PARALLEL));
            let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() else { return };
            pool.install(|| {
                paths.par_iter().enumerate().for_each_with(tx, |tx, (i, path)| {
                    if halt.load(Ordering::Relaxed) {
                        return;
                    }
                    let result = match scan(path, db.as_ref(), &halt) {
                        Ok(Some(scanned)) => Ok(scanned),
                        Ok(None) => return,
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send((i, result));
                    ctx.request_repaint();
                });
            });
        });
        self.run = Some(Run { results, stop });
    }

    /// Replaces the bad page list, e.g. once pages have been added to it or
    /// forgotten. Comics already checked are compared with it straight away.
    pub fn set_known(&mut self, known: Vec<BadPage>, ctx: &egui::Context) {
        let never_checked = self.known.is_empty() && self.run.is_none() && self.checked == 0;
        self.known = known;
        self.pictures.retain(|id, _| self.known.iter().any(|b| b.id == *id));
        if never_checked && !self.known.is_empty() {
            self.start(ctx);
        } else {
            self.refind();
        }
    }

    /// Forgets what was found in comics that have changed since, such as
    /// ones whose bad pages were just removed.
    pub fn library_changed(&mut self, comics: &[ComicRecord]) {
        let stamps: HashMap<&Path, FileStamp> = comics.iter().map(|c| (c.path.as_path(), (c.size, c.modified))).collect();
        let changed: Vec<usize> = self
            .scanned
            .iter()
            .filter(|(i, scanned)| stamps.get(self.comics[**i].as_path()) != Some(&scanned.stamp))
            .map(|(i, _)| *i)
            .collect();
        if changed.is_empty() {
            return;
        }
        for i in changed {
            self.scanned.remove(&i);
            self.removing.remove(&self.comics[i]);
            self.unticked.retain(|(path, _)| *path != self.comics[i]);
        }
        self.refind();
    }

    fn poll(&mut self) {
        let Some(run) = &self.run else { return };
        let mut arrived = Vec::new();
        while let Ok(result) = run.results.try_recv() {
            arrived.push(result);
        }
        for (i, result) in arrived {
            self.checked += 1;
            match result {
                Ok(scanned) => {
                    self.scanned.insert(i, scanned);
                    if let Some(finding) = self.find(i) {
                        let at = self.findings.partition_point(|f| self.comic_order(f.comic, i).is_lt());
                        self.findings.insert(at, finding);
                    }
                }
                Err(e) => self.errors.push((self.comics[i].clone(), e)),
            }
        }
        if self.checked == self.comics.len() {
            self.run = None;
            self.errors.sort_by(|a, b| natural_cmp(&a.0.to_string_lossy(), &b.0.to_string_lossy()));
        }
    }

    fn comic_order(&self, a: usize, b: usize) -> std::cmp::Ordering {
        natural_cmp(&self.comics[a].to_string_lossy(), &self.comics[b].to_string_lossy())
    }

    /// The pages of comic `i` that look like bad pages.
    fn find(&self, i: usize) -> Option<Finding> {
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

    fn refind(&mut self) {
        let mut findings: Vec<Finding> = self.scanned.keys().filter_map(|&i| self.find(i)).collect();
        findings.sort_by(|a, b| self.comic_order(a.comic, b.comic));
        self.findings = findings;
    }

    /// Findings that aren't having their bad pages removed.
    fn visible(&self) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(|f| !self.removing.contains(&self.comics[f.comic]))
    }

    /// Whether page `n` of a comic found to have bad pages is to be removed.
    fn ticked(&self, finding: &Finding, n: usize) -> bool {
        let Some(scanned) = self.scanned.get(&finding.comic) else { return false };
        !self.unticked.contains(&(self.comics[finding.comic].clone(), scanned.pages[n].name.clone()))
    }

    /// The bad pages comic `i`'s pages look like, by page name.
    fn matches(&self, i: usize) -> HashMap<&str, i64> {
        let (Some(scanned), Some(finding)) = (self.scanned.get(&i), self.findings.iter().find(|f| f.comic == i)) else {
            return HashMap::new();
        };
        finding.pages.iter().map(|&(n, id)| (scanned.pages[n].name.as_str(), id)).collect()
    }

    /// The names of comic `i`'s pages, if they're known.
    fn page_names(&self, i: usize) -> Option<Vec<&str>> {
        match (self.scanned.get(&i), self.names.get(&i)) {
            (Some(scanned), _) => Some(scanned.pages.iter().map(|p| p.name.as_str()).collect()),
            (None, Some(Ok((_, names)))) => Some(names.iter().map(String::as_str).collect()),
            _ => None,
        }
    }

    /// The pages of comic `i` to be removed: those that look like bad pages,
    /// unless unticked, and those the user added.
    fn to_remove(&self, i: usize) -> HashSet<&str> {
        let path = &self.comics[i];
        let matches = self.matches(i);
        let mut pages: HashSet<&str> =
            matches.keys().copied().filter(|name| !self.unticked.contains(&(path.clone(), (*name).to_owned()))).collect();
        pages.extend(self.added.iter().filter(|(p, _)| p == path).map(|(_, name)| name.as_str()));
        pages
    }

    /// Removes or keeps page `name` of comic `i`.
    fn set_removed(&mut self, i: usize, name: &str, remove: bool) {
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
    fn kept(&self, i: usize) -> Vec<String> {
        let Some(names) = self.page_names(i) else { return Vec::new() };
        let remove = self.to_remove(i);
        names.into_iter().filter(|name| !remove.contains(name)).map(str::to_owned).collect()
    }

    /// The comics to rewrite and the pages each keeps: those with a page to
    /// remove, unless every page would go.
    fn removals(&self) -> Vec<(PathBuf, (FileStamp, Vec<String>))> {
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

    pub fn show(&mut self, ctx: &egui::Context) -> Option<BadPagesOutcome> {
        self.poll();
        let title = "Find Bad Pages";
        let mut outcome = None;
        let mut open = true;
        egui::Window::new(title)
            .title_bar(false)
            .default_size([720.0, 600.0])
            .show(ctx, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                open = !window_header(ui, title);
                if self.known.is_empty() {
                    empty_list(ui);
                    return;
                }
                outcome = self.header(ui);
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    if let Some(o) = self.list(ui) {
                        outcome = Some(o);
                    }
                    if let Some(o) = self.body(ui) {
                        outcome = Some(o);
                    }
                });
            });
        if !open {
            outcome = Some(BadPagesOutcome::Close);
        }
        outcome
    }

    fn header(&mut self, ui: &mut egui::Ui) -> Option<BadPagesOutcome> {
        ui.weak(format!("Checking {}", self.scope));
        let total = self.comics.len();
        ui.horizontal(|ui| {
            if self.run.is_some() {
                ui.spinner();
                ui.label(format!("{} of {total} comics checked…", self.checked));
                if ui.button("Stop").clicked() {
                    if let Some(run) = self.run.take() {
                        run.stop.store(true, Ordering::Relaxed);
                    }
                    self.stopped = true;
                }
            } else {
                let checked = if self.stopped { format!("Stopped after {} of {total} comics", self.checked) } else { format!("{total} comics checked") };
                ui.label(format!("{checked}, {} with bad pages.", self.visible().count()));
                if ui
                    .button("Check Again")
                    .on_hover_text("Comics that haven't changed since they were last checked are quick to check again")
                    .clicked()
                {
                    self.start(ui.ctx());
                }
            }
        });
        if self.cbr_count > 0 {
            ui.weak(format!("{} CBR comics weren't checked, as pages can't be removed from them. Convert them to CBZ first.", self.cbr_count));
        }

        let removals = self.removals();
        if removals.is_empty() {
            return None;
        }
        let mut outcome = None;
        ui.horizontal(|ui| {
            let count = removals.len();
            let label = if count == 1 { "Remove Bad Pages from 1 Comic".to_owned() } else { format!("Remove Bad Pages from {count} Comics") };
            if ui.button(label).on_hover_text("Rewrites these comics without the ticked pages; originals are moved to the Trash").clicked() {
                self.removing.extend(removals.iter().map(|(path, _)| path.clone()));
                outcome = Some(BadPagesOutcome::Remove(removals));
            }
        });
        outcome
    }

    /// The bad page list, with how many comics each was found in.
    fn list(&mut self, ui: &mut egui::Ui) -> Option<BadPagesOutcome> {
        let mut found_in: HashMap<i64, usize> = HashMap::new();
        for finding in self.visible() {
            let ids: HashSet<i64> = finding.pages.iter().map(|(_, id)| *id).collect();
            for id in ids {
                *found_in.entry(id).or_default() += 1;
            }
        }
        let mut outcome = None;
        section(ui, &format!("Bad page list ({})", self.known.len()));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
            for bad in &self.known {
                let picture = picture(&mut self.pictures, bad, ui.ctx());
                ui.allocate_ui_with_layout(vec2(LIST_TILE.x + 16.0, 0.0), egui::Layout::top_down(egui::Align::Center), |ui| {
                    show_picture(ui, picture.as_ref(), LIST_TILE).on_hover_text(format!("Marked in {}", bad.label));
                    let count = found_in.get(&bad.id).copied().unwrap_or(0);
                    ui.label(RichText::new(if count == 1 { "1 comic".to_owned() } else { format!("{count} comics") }).small());
                    if ui.small_button("Forget").on_hover_text("Take it off the list").clicked() {
                        outcome = Some(BadPagesOutcome::Forget(bad.id));
                    }
                });
            }
        });
        ui.add_space(4.0);
        ui.weak("Add to the list in the page editor: select pages and click Mark as Bad.");
        outcome
    }

    fn body(&mut self, ui: &mut egui::Ui) -> Option<BadPagesOutcome> {
        let mut outcome = None;
        section(ui, "Found");
        let ids: Vec<usize> = self.visible().map(|f| f.comic).collect();
        for comic in ids {
            let Some(finding) = self.findings.iter().find(|f| f.comic == comic) else { continue };
            let path = &self.comics[comic];
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if let Some(o) = comic_link(ui, path) {
                    outcome = Some(o);
                }
                if ui.small_button("Edit Pages…").on_hover_text("Open it in the page editor with its bad pages removed").clicked()
                {
                    outcome = Some(BadPagesOutcome::EditPages(path.clone()));
                }
            });
            let ticked: Vec<bool> = finding.pages.iter().map(|&(n, _)| self.ticked(finding, n)).collect();
            let pages: Vec<(usize, String, bool, Option<&BadPage>)> = finding
                .pages
                .iter()
                .zip(ticked)
                .map(|(&(n, id), ticked)| {
                    let name = self.scanned.get(&comic).map(|s| s.pages[n].name.clone()).unwrap_or_default();
                    (n, name, ticked, self.known.iter().find(|b| b.id == id))
                })
                .collect();
            let every_page = self.kept(comic).is_empty();
            ui.indent(path, |ui| {
                for (n, name, ticked, bad) in pages {
                    ui.horizontal(|ui| {
                        let mut tick = ticked;
                        if ui.checkbox(&mut tick, "").on_hover_text("Remove this page").changed() {
                            let key = (path.clone(), name.clone());
                            if tick {
                                self.unticked.remove(&key);
                            } else {
                                self.unticked.insert(key);
                            }
                        }
                        if let Some(bad) = bad {
                            let picture = picture(&mut self.pictures, bad, ui.ctx());
                            show_picture(ui, picture.as_ref(), MATCH_TILE).on_hover_text(format!("Looks like the bad page marked in {}", bad.label));
                        }
                        ui.label(format!("Page {}", n + 1));
                        ui.weak(name);
                    });
                }
                if every_page {
                    ui.colored_label(theme::palette().neutral, "Every ticked page looks like a bad page, so it's left alone.");
                }
            });
        }
        if self.visible().next().is_none() && self.run.is_none() {
            ui.add_space(12.0);
            let text = if self.stopped { "None found in the comics checked." } else { "None found." };
            ui.label(text);
        }
        if !self.errors.is_empty() {
            section(ui, &format!("Couldn't be checked ({})", self.errors.len()));
            for (path, error) in &self.errors {
                ui.horizontal_wrapped(|ui| {
                    if let Some(o) = comic_link(ui, path) {
                        outcome = Some(o);
                    }
                    ui.colored_label(theme::palette().negative, error);
                });
            }
        }
        outcome
    }
}

/// Tidy Up's review.
impl BadPagesDialog {
    /// Shows the comics being tidied for the user to check, filling `size`
    /// of Tidy Up's window.
    pub fn review(&mut self, ui: &mut egui::Ui, size: Vec2) -> Option<BadPagesOutcome> {
        self.poll();
        self.poll_review(ui.ctx());
        let top = ui.cursor().top();
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        self.review_header(ui);
        ui.separator();
        // Room for the footer below.
        let height = (size.y - (ui.cursor().top() - top) - 44.0).max(200.0);
        ui.horizontal_top(|ui| {
            ui.set_height(height);
            let top_down = egui::Layout::top_down(egui::Align::Min);
            ui.allocate_ui_with_layout(vec2(REVIEW_LIST_WIDTH, height), top_down, |ui| {
                ui.set_width(REVIEW_LIST_WIDTH);
                self.comic_list(ui);
            });
            ui.separator();
            ui.allocate_ui_with_layout(vec2(ui.available_width(), height), top_down, |ui| self.pages(ui, height));
        });
        ui.separator();
        let outcome = self.review_footer(ui);
        if outcome.is_some() {
            return outcome;
        }
        if self.marking == 0 && !(self.marked_pages.is_empty() && self.marked_errors.is_empty()) {
            let pages = std::mem::take(&mut self.marked_pages);
            let errors = std::mem::take(&mut self.marked_errors);
            return Some(BadPagesOutcome::MarkBad { pages, errors });
        }
        None
    }

    fn poll_review(&mut self, ctx: &egui::Context) {
        while let Ok(marked) = self.marked.1.try_recv() {
            self.marking -= 1;
            match marked {
                Ok(page) => self.marked_pages.push(page),
                Err(e) => self.marked_errors.push(e),
            }
        }
        // Until the user picks one, the first comic found to have bad pages.
        let first_found = self.order.iter().copied().find(|&i| self.findings.iter().any(|f| f.comic == i));
        let open = self.review.as_ref().map(|r| r.comic);
        let first = match (self.picked_comic, first_found) {
            (false, Some(found)) => Some(found),
            _ => open.or_else(|| self.order.first().copied()),
        };
        if let Some(comic) = first
            && open != Some(comic)
        {
            self.open_comic(comic, ctx);
        }
        if let Some(images) = self.review.as_mut().and_then(|r| r.images.as_mut()) {
            // Their fingerprints are already known, from checking the comic.
            images.poll(ctx);
        }
    }

    fn open_comic(&mut self, comic: usize, ctx: &egui::Context) {
        let path = &self.comics[comic];
        if !self.names.contains_key(&comic) {
            let names = match self.scanned.get(&comic) {
                Some(scanned) => Ok((scanned.stamp, scanned.pages.iter().map(|p| p.name.clone()).collect())),
                None => crate::convert::version(path).and_then(|stamp| archive::page_names(path).map(|names| (stamp, names))).map_err(|e| format!("{e:#}")),
            };
            self.names.insert(comic, names);
        }
        let images = match &self.names[&comic] {
            Ok((_, names)) => Some(PageImages::load(path, names, ctx)),
            Err(_) => None,
        };
        self.review = Some(Review { comic, images, picks: PagePicks::default() });
    }

    fn review_header(&mut self, ui: &mut egui::Ui) {
        let total = self.comics.len();
        ui.horizontal(|ui| {
            ui.heading("Remove Bad Pages");
            if self.run.is_some() {
                ui.spinner();
                ui.weak(format!("{} of {total} comics checked…", self.checked));
                if ui.small_button("Stop Checking").clicked() {
                    if let Some(run) = self.run.take() {
                        run.stop.store(true, Ordering::Relaxed);
                    }
                    self.stopped = true;
                }
            } else if self.known.is_empty() {
                ui.weak("The bad page list is empty");
            } else {
                let found = self.order.iter().filter(|&&i| self.findings.iter().any(|f| f.comic == i)).count();
                let checked = if self.stopped { format!("Stopped after {} of {total}", self.checked) } else { crate::tidy::count(total) };
                ui.weak(format!("{checked} checked, {found} with pages that look like bad pages"));
            }
        });
        let text = if self.known.is_empty() {
            "Look through the pages for ones that shouldn't be there, such as scanner credits or adverts. \
             Select them and click Mark as Bad to remove them, and to look for them in the other comics and next time."
        } else {
            "Pages that look like ones on the bad page list are marked to be removed. Look through the pages to check: \
             double-click a page to remove or keep it, or select pages and click Mark as Bad to look for them in the other comics too."
        };
        ui.label(RichText::new(text).small().weak());
        if self.cbr_count > 0 {
            ui.label(RichText::new(format!("{} CBRs aren't shown, as pages can't be removed from them.", self.cbr_count)).small().weak());
        }
    }

    /// Every comic, those with pages to remove first.
    fn comic_list(&mut self, ui: &mut egui::Ui) {
        let palette = theme::palette();
        let open = self.review.as_ref().map(|r| r.comic);
        let (with, without): (Vec<usize>, Vec<usize>) = self.order.iter().partition(|&&i| !self.to_remove(i).is_empty());
        let mut clicked = None;
        egui::ScrollArea::vertical().id_salt("review_comics").auto_shrink(false).show(ui, |ui| {
            for i in with.into_iter().chain(without) {
                let path = &self.comics[i];
                let response = ui.add(super::widgets::selectable(open == Some(i), file_name(path).into_owned()));
                if response.on_hover_text(path.display().to_string()).clicked() {
                    clicked = Some(i);
                }
                let error = self.errors.iter().find(|(p, _)| p == path).map(|(_, e)| e);
                let (color, status) = match (error, self.names.get(&i)) {
                    (_, Some(Err(e))) | (Some(e), _) => (palette.negative, format!("Can't be read: {e}")),
                    _ => match self.to_remove(i).len() {
                        0 if self.scanned.contains_key(&i) || self.known.is_empty() => (ui.visuals().weak_text_color(), "Nothing to remove".to_owned()),
                        0 if self.run.is_some() => (ui.visuals().weak_text_color(), "Checking…".to_owned()),
                        0 => (ui.visuals().weak_text_color(), "Not checked".to_owned()),
                        _ if self.kept(i).is_empty() => (palette.neutral, "Every page would go, so it's left alone".to_owned()),
                        1 => (palette.negative, "1 page to remove".to_owned()),
                        n => (palette.negative, format!("{n} pages to remove")),
                    },
                };
                ui.indent(i, |ui| ui.label(RichText::new(status).small().color(color)));
                ui.add_space(2.0);
            }
        });
        if let Some(i) = clicked {
            self.picked_comic = true;
            if open != Some(i) {
                self.open_comic(i, ui.ctx());
            }
        }
    }

    /// The open comic's pages, a toolbar above and a preview beside them.
    fn pages(&mut self, ui: &mut egui::Ui, height: f32) {
        let Some(comic) = self.review.as_ref().map(|r| r.comic) else {
            ui.weak("No comics to check.");
            return;
        };
        let names: Vec<String> = match self.names.get(&comic) {
            Some(Ok((_, names))) => names.clone(),
            Some(Err(e)) => {
                ui.colored_label(theme::palette().negative, format!("Its pages can't be read: {e}"));
                return;
            }
            None => return loading(ui, "Reading pages…"),
        };
        let path = self.comics[comic].clone();
        let to_remove: HashSet<String> = self.to_remove(comic).into_iter().map(str::to_owned).collect();
        let matches: HashMap<String, i64> = self.matches(comic).into_iter().map(|(n, id)| (n.to_owned(), id)).collect();

        let toolbar_top = ui.cursor().top();
        self.page_toolbar(ui, comic, &names, &to_remove);
        let height = height - (ui.cursor().top() - toolbar_top);
        let preview_width = REVIEW_PREVIEW_WIDTH.min(ui.available_width() * 0.35);
        let grid_width = ui.available_width() - preview_width - 16.0;

        let mut clicked = None;
        let mut toggled = None;
        let known = &self.known;
        let Some(review) = &mut self.review else { return };
        ui.horizontal_top(|ui| {
            ui.set_height(height);
            let top_down = egui::Layout::top_down(egui::Align::Min);
            ui.allocate_ui_with_layout(vec2(grid_width, height), top_down, |ui| {
                egui::ScrollArea::vertical().id_salt(("review_pages", &path)).auto_shrink(false).show(ui, |ui| {
                    let Some(images) = &review.images else { return };
                    ui.spacing_mut().item_spacing = vec2(TILE_GAP, TILE_GAP);
                    let columns = page_tiles::columns(ui.available_width());
                    for (row, chunk) in names.chunks(columns).enumerate() {
                        ui.horizontal(|ui| {
                            for (col, name) in chunk.iter().enumerate() {
                                let n = row * columns + col;
                                let bad = matches.get(name).and_then(|id| known.iter().find(|b| b.id == *id));
                                let look = TileLook {
                                    selected: review.picks.contains(name),
                                    removed: to_remove.contains(name),
                                    cover: false,
                                    bad: bad.map(|b| b.label.as_str()),
                                    number: Some(n + 1),
                                };
                                let response = images.tile(ui, name, &look, Sense::click());
                                if response.double_clicked() {
                                    toggled = Some(name.clone());
                                } else if response.clicked() {
                                    clicked = Some(n);
                                }
                            }
                        });
                    }
                });
            });
            ui.separator();
            ui.allocate_ui_with_layout(vec2(preview_width, height), top_down, |ui| {
                ui.set_width(preview_width);
                let Some(images) = &mut review.images else { return };
                let focus = review.picks.focus.clone();
                let palette = theme::palette();
                let status = focus.as_ref().and_then(|name| match (to_remove.contains(name), matches.contains_key(name)) {
                    (true, true) => Some((palette.negative, "Looks like a bad page: will be removed")),
                    (true, false) => Some((palette.negative, "Will be removed")),
                    (false, true) => Some((palette.neutral, "Looks like a bad page, but kept")),
                    (false, false) => None,
                });
                images.preview(ui, focus.as_deref(), preview_width, height, status);
            });
        });

        if let Some(n) = clicked {
            let modifiers = ui.input(|i| i.modifiers);
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            review.picks.click(&names, n, modifiers);
            ui.ctx().request_repaint();
        }
        if let Some(name) = toggled {
            let remove = !to_remove.contains(&name);
            self.set_removed(comic, &name, remove);
            ui.ctx().request_repaint();
        }
    }

    fn page_toolbar(&mut self, ui: &mut egui::Ui, comic: usize, names: &[String], to_remove: &HashSet<String>) {
        let Some(review) = &self.review else { return };
        let selected: Vec<String> = names.iter().filter(|n| review.picks.contains(n)).cloned().collect();
        let all_removed = !selected.is_empty() && selected.iter().all(|n| to_remove.contains(n));
        let mut toggle = false;
        let mut mark = false;
        ui.horizontal(|ui| {
            toggle = ui
                .add_enabled(!selected.is_empty(), egui::Button::new(if all_removed { "Keep" } else { "Remove" }))
                .on_hover_text("Remove or keep the selected pages (Delete)")
                .clicked();
            mark = ui
                .add_enabled(!selected.is_empty() && self.marking == 0, egui::Button::new("Mark as Bad"))
                .on_hover_text("Remove the selected pages and add them to the bad page list, so they're found in the other comics too")
                .clicked();
            let pages = match to_remove.len() {
                0 => format!("{} pages", names.len()),
                n => format!("{} pages, {n} to be removed", names.len()),
            };
            ui.weak(pages);
            if self.marking > 0 {
                loading(ui, "Adding to the bad page list…");
            }
        });
        ui.label(RichText::new("Double-click a page to remove or keep it. Ctrl+click or Shift+click selects more than one.").small().weak());
        ui.add_space(4.0);

        let keys = ui.input(|i| {
            let delete = i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace);
            (delete, i.modifiers.command && i.key_pressed(egui::Key::A))
        });
        if !ui.ctx().egui_wants_keyboard_input() {
            toggle |= keys.0 && !selected.is_empty();
            if keys.1
                && let Some(review) = &mut self.review
            {
                review.picks.selected = names.iter().cloned().collect();
            }
        }
        if toggle {
            for name in &selected {
                self.set_removed(comic, name, !all_removed);
            }
        }
        if mark {
            self.mark_bad(comic, names, &selected, ui.ctx());
        }
    }

    /// Removes `selected` pages of comic `i` and reads them in the
    /// background to add them to the bad page list, apart from ones that
    /// already look like a page on it.
    fn mark_bad(&mut self, i: usize, names: &[String], selected: &[String], ctx: &egui::Context) {
        let matches: HashSet<String> = self.matches(i).into_keys().map(str::to_owned).collect();
        let mut to_read = Vec::new();
        for name in selected {
            self.set_removed(i, name, true);
            if !matches.contains(name) {
                let number = names.iter().position(|n| n == name).map_or(0, |n| n + 1);
                to_read.push((name.clone(), number));
            }
        }
        if to_read.is_empty() {
            return;
        }
        self.marking += to_read.len();
        page_tiles::read_bad_pages(&self.comics[i], to_read, self.marked.0.clone(), ctx);
    }

    /// Remove the pages and go on, go on without, or stop tidying.
    fn review_footer(&self, ui: &mut egui::Ui) -> Option<BadPagesOutcome> {
        let removals = self.removals();
        let pages: usize = removals.iter().map(|(path, (_, kept))| {
            let i = self.comics.iter().position(|c| c == path).unwrap_or_default();
            self.page_names(i).map_or(0, |names| names.len() - kept.len())
        }).sum();
        let busy = if self.run.is_some() {
            Some("Wait for every comic to be checked, or stop checking")
        } else if self.marking > 0 {
            Some("Wait for the pages to be added to the bad page list")
        } else {
            None
        };
        let mut outcome = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Removed pages go with the originals, which are moved to the Trash.").small().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if removals.is_empty() {
                    let next = ui.add_enabled(busy.is_none(), egui::Button::new("Continue")).on_hover_text("Nothing to remove: go on to the next step");
                    if next.on_disabled_hover_text(busy.unwrap_or_default()).clicked() {
                        outcome = Some(BadPagesOutcome::Continue);
                    }
                } else {
                    let label = match (pages, removals.len()) {
                        (1, _) => "Remove 1 Page and Continue".to_owned(),
                        (p, 1) => format!("Remove {p} Pages and Continue"),
                        (p, c) => format!("Remove {p} Pages from {c} Comics and Continue"),
                    };
                    let remove = ui
                        .add_enabled(busy.is_none(), egui::Button::new(label))
                        .on_hover_text("Rewrites these comics without those pages; originals are moved to the Trash")
                        .on_disabled_hover_text(busy.unwrap_or_default());
                    if remove.clicked() {
                        outcome = Some(BadPagesOutcome::Remove(removals));
                    }
                    let skip = ui.add_enabled(busy.is_none(), egui::Button::new("Continue Without Removing"));
                    if skip.on_disabled_hover_text(busy.unwrap_or_default()).clicked() {
                        outcome = Some(BadPagesOutcome::Continue);
                    }
                }
                if ui.button("Stop Tidying").on_hover_text("The comics stay on To Tidy").clicked() {
                    outcome = Some(BadPagesOutcome::Close);
                }
            });
        });
        outcome
    }
}

fn file_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()
}

/// Fingerprints a comic's pages, or takes them from the database if the
/// comic hasn't changed since they were. `None` if stopped.
fn scan(path: &Path, db: Option<&Mutex<Database>>, stop: &AtomicBool) -> anyhow::Result<Option<Scanned>> {
    let stamp = file_stamp(&std::fs::metadata(path)?);
    if let Some(db) = db
        && let Ok(db) = db.lock()
        && let Ok(Some(pages)) = db.page_fingerprints(path, stamp)
    {
        return Ok(Some(Scanned { stamp, pages }));
    }
    let Some(pages) = bad_pages::fingerprint_comic(path, stop)? else { return Ok(None) };
    if let Some(db) = db
        && let Ok(db) = db.lock()
        && let Err(e) = db.set_page_fingerprints(path, stamp, &pages)
    {
        // Only costs reading the comic again next time.
        eprintln!("page fingerprints: {}: {e:#}", path.display());
    }
    Ok(Some(Scanned { stamp, pages }))
}

fn empty_list(ui: &mut egui::Ui) {
    ui.add_space(12.0);
    ui.label("The bad page list is empty.");
    ui.add_space(6.0);
    ui.label(
        "Open a comic in the page editor (right-click it → Edit Pages…), select pages you don't want, \
         such as scanner credits or adverts, and click Mark as Bad. Find Bad Pages then looks for pages \
         that look the same in every comic, even if they've been resized or saved in another format.",
    );
    ui.add_space(12.0);
}

/// The texture for a bad page's picture, decoded the first time it's shown.
fn picture(pictures: &mut HashMap<i64, Option<egui::TextureHandle>>, bad: &BadPage, ctx: &egui::Context) -> Option<egui::TextureHandle> {
    pictures
        .entry(bad.id)
        .or_insert_with(|| {
            let image = image::load_from_memory(&bad.thumbnail).ok()?.to_rgba8();
            let size = [image.width() as usize, image.height() as usize];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &image);
            Some(ctx.load_texture(format!("bad-page:{}", bad.id), image, Default::default()))
        })
        .clone()
}

fn show_picture(ui: &mut egui::Ui, texture: Option<&egui::TextureHandle>, size: egui::Vec2) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    match texture {
        Some(texture) => {
            let scale = (size.x / texture.size_vec2().x).min(size.y / texture.size_vec2().y);
            let fitted = egui::Rect::from_center_size(rect.center(), texture.size_vec2() * scale);
            egui::Image::from_texture(texture).paint_at(ui, fitted);
        }
        None => {
            ui.painter().rect_filled(rect, 2.0, ui.visuals().faint_bg_color);
        }
    }
    response
}

/// The comic's file name as a link that shows it in the library.
fn comic_link(ui: &mut egui::Ui, path: &Path) -> Option<BadPagesOutcome> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let response = ui.link(RichText::new(name)).on_hover_text(format!("{}\nClick to show it in the library", path.display()));
    response.clicked().then(|| BadPagesOutcome::Show(path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bad_pages::Fingerprint;

    fn fingerprint(seed: u8) -> Fingerprint {
        let image = image::RgbImage::from_fn(60, 90, |x, y| {
            let on = (x / 10 + y / 10 + u32::from(seed)) % 3 == 0;
            image::Rgb(if on { [20, 20, 20] } else { [230, 230, 230] })
        });
        Fingerprint::of(&image::DynamicImage::ImageRgb8(image))
    }

    fn page(name: &str, seed: u8) -> PageFingerprint {
        PageFingerprint { name: name.into(), fingerprint: Some(fingerprint(seed)) }
    }

    fn dialog(ctx: &egui::Context) -> BadPagesDialog {
        let comics = vec![(PathBuf::from("/c/b.cbz"), Format::Cbz), (PathBuf::from("/c/a.cbz"), Format::Cbz), (PathBuf::from("/c/x.cbr"), Format::Cbr)];
        // No bad pages yet, so nothing is read.
        let mut d = BadPagesDialog::new("test".into(), comics, Vec::new(), PathBuf::from("/nonexistent/library.db"), ctx);
        assert!(d.run.is_none());
        assert_eq!((d.comics.len(), d.cbr_count), (2, 1));
        d.scanned.insert(0, Scanned { stamp: (1, 1), pages: vec![page("01.jpg", 0), page("02.jpg", 1), page("zz.jpg", 2)] });
        d.scanned.insert(1, Scanned { stamp: (1, 1), pages: vec![page("01.jpg", 2)] });
        d.checked = 2;
        d
    }

    #[test]
    fn finds_bad_pages_and_what_each_comic_keeps() {
        let ctx = egui::Context::default();
        let mut d = dialog(&ctx);
        let credits = BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() };
        d.set_known(vec![credits], &ctx);
        assert!(d.run.is_none(), "already checked: compared without reading the comics again");

        let found: Vec<(&Path, &[(usize, i64)])> = d.findings.iter().map(|f| (d.comics[f.comic].as_path(), f.pages.as_slice())).collect();
        assert_eq!(found, [(Path::new("/c/a.cbz"), &[(0, 1)][..]), (Path::new("/c/b.cbz"), &[(2, 1)][..])]);
        assert_eq!(d.kept(d.findings[1].comic), ["01.jpg", "02.jpg"]);
        assert!(d.kept(d.findings[0].comic).is_empty(), "every page is bad, so it's left alone");
        assert_eq!(d.removals(), [(PathBuf::from("/c/b.cbz"), ((1, 1), vec!["01.jpg".to_owned(), "02.jpg".to_owned()]))]);

        // Not really bad: kept.
        d.unticked.insert((PathBuf::from("/c/b.cbz"), "zz.jpg".to_owned()));
        assert_eq!(d.kept(d.findings[1].comic), ["01.jpg", "02.jpg", "zz.jpg"]);
        assert!(d.removals().is_empty());

        d.set_known(Vec::new(), &ctx);
        assert!(d.findings.is_empty(), "forgotten");
    }

    #[test]
    fn pages_can_be_removed_and_kept_by_hand() {
        let ctx = egui::Context::default();
        let mut d = dialog(&ctx);
        d.set_known(vec![BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() }], &ctx);
        let b = 0;
        assert_eq!(d.to_remove(b), HashSet::from(["zz.jpg"]));

        // Missed: removed by hand.
        d.set_removed(b, "01.jpg", true);
        assert_eq!(d.kept(b), ["02.jpg"]);
        // Not really bad: kept.
        d.set_removed(b, "zz.jpg", false);
        assert_eq!(d.kept(b), ["02.jpg", "zz.jpg"]);
        assert_eq!(d.removals(), [(PathBuf::from("/c/b.cbz"), ((1, 1), vec!["02.jpg".to_owned(), "zz.jpg".to_owned()]))]);

        d.set_removed(b, "01.jpg", false);
        d.set_removed(b, "zz.jpg", true);
        assert_eq!(d.kept(b), ["01.jpg", "02.jpg"], "back as found");
        assert!(d.added.is_empty() && d.unticked.is_empty());
    }

    #[test]
    fn pages_can_be_removed_from_comics_not_checked() {
        let ctx = egui::Context::default();
        let comics = vec![(PathBuf::from("/c/new.cbz"), Format::Cbz)];
        // The bad page list is empty, so nothing is checked.
        let mut d = BadPagesDialog::new("test".into(), comics, Vec::new(), PathBuf::from("/nonexistent/library.db"), &ctx);
        assert!(d.removals().is_empty());
        d.names.insert(0, Ok(((1, 1), vec!["01.jpg".into(), "02.jpg".into(), "credits.jpg".into()])));
        d.set_removed(0, "credits.jpg", true);
        assert_eq!(d.removals(), [(PathBuf::from("/c/new.cbz"), ((1, 1), vec!["01.jpg".to_owned(), "02.jpg".to_owned()]))]);
    }

    #[test]
    fn marking_pages_found_already_reads_nothing() {
        let ctx = egui::Context::default();
        let mut d = dialog(&ctx);
        d.set_known(vec![BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() }], &ctx);
        d.set_removed(0, "zz.jpg", false);
        let names: Vec<String> = ["01.jpg", "02.jpg", "zz.jpg"].map(str::to_owned).to_vec();
        d.mark_bad(0, &names, &["zz.jpg".to_owned()], &ctx);
        assert_eq!(d.marking, 0, "it's on the list already");
        assert_eq!(d.to_remove(0), HashSet::from(["zz.jpg"]), "removed again");
    }

    #[test]
    fn forgets_comics_that_changed() {
        let ctx = egui::Context::default();
        let mut d = dialog(&ctx);
        d.set_known(vec![BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() }], &ctx);
        let summary = |pages| crate::archive::Summary { format: Format::Cbz, page_count: pages, recompressible_pages: 0, comic_info: None };
        let records = [
            ComicRecord::from_summary(PathBuf::from("/c/a.cbz"), 1, 1, 0, summary(1)),
            // Rewritten without its bad page.
            ComicRecord::from_summary(PathBuf::from("/c/b.cbz"), 2, 9, 0, summary(2)),
        ];
        d.library_changed(&records);
        assert_eq!(d.findings.len(), 1);
        assert_eq!(d.comics[d.findings[0].comic], Path::new("/c/a.cbz"));
    }
}
