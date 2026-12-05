//! The Find Bad Pages window: looks through comics for pages that look like
//! ones on the bad page list (scanner credits, adverts), and keeps the list.
//! It isn't modal, so comics it lists can be opened in the library while it
//! stays up. Every page found is ticked; untick one that isn't really bad
//! to keep it.
//!
//! Tidy Up uses it too, for just the comics being tidied, with buttons to
//! go on to the next step instead of the bad page list.
//!
//! Every page has to be decoded to be fingerprinted, which takes a while, so
//! fingerprints are kept in the library database until their comic changes.
//! Checking again, or after adding to the list, only reads new comics.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use egui::{RichText, Sense, vec2};
use rayon::prelude::*;

use super::widgets::{section, window_header};
use crate::archive::Format;
use crate::bad_pages::{self, BadPage, PageFingerprint};
use crate::library::{ComicRecord, Database, FileStamp, file_stamp};
use crate::theme;
use crate::util::natural_cmp;

/// Most comics fingerprinted at once. Decoding pages is the slow part, but
/// the library is often on a network share, where many reads just queue up.
const MAX_PARALLEL: usize = 8;

/// A bad page's picture in the list, and beside each page found.
const LIST_TILE: egui::Vec2 = vec2(60.0, 90.0);
const MATCH_TILE: egui::Vec2 = vec2(20.0, 30.0);

pub enum BadPagesOutcome {
    Close,
    /// Select this comic in the library.
    Show(PathBuf),
    /// Open the page editor, with the bad pages it finds removed.
    EditPages(PathBuf),
    /// Rewrite these comics keeping only these pages.
    Remove(Vec<(PathBuf, Vec<String>)>),
    /// Tidy Up: go on without removing anything.
    Continue,
    /// Take this page off the bad page list.
    Forget(i64),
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
    /// Part of Tidy Up rather than Find Bad Pages.
    tidy: bool,
}

impl Drop for BadPagesDialog {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            run.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl BadPagesDialog {
    pub fn new(scope: String, comics: Vec<(PathBuf, Format)>, known: Vec<BadPage>, db_path: PathBuf, ctx: &egui::Context) -> Self {
        Self::with_purpose(scope, comics, known, db_path, false, ctx)
    }

    /// The Tidy Up step that removes bad pages from the comics being tidied.
    pub fn for_tidy_up(comics: Vec<(PathBuf, Format)>, known: Vec<BadPage>, db_path: PathBuf, ctx: &egui::Context) -> Self {
        Self::with_purpose("the comics being tidied".to_owned(), comics, known, db_path, true, ctx)
    }

    fn with_purpose(
        scope: String,
        comics: Vec<(PathBuf, Format)>,
        known: Vec<BadPage>,
        db_path: PathBuf,
        tidy: bool,
        ctx: &egui::Context,
    ) -> Self {
        let cbr_count = comics.iter().filter(|(_, format)| *format == Format::Cbr).count();
        let comics = comics.into_iter().filter(|(_, format)| *format == Format::Cbz).map(|(path, _)| path).collect();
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
            tidy,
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

    /// The pages a comic keeps once its ticked bad pages are removed; empty
    /// if every page would go.
    fn kept(&self, finding: &Finding) -> Vec<String> {
        let Some(scanned) = self.scanned.get(&finding.comic) else { return Vec::new() };
        let bad: HashSet<usize> = finding.pages.iter().map(|(n, _)| *n).filter(|&n| self.ticked(finding, n)).collect();
        scanned.pages.iter().enumerate().filter(|(n, _)| !bad.contains(n)).map(|(_, p)| p.name.clone()).collect()
    }

    /// The comics to rewrite and the pages each keeps: those with a page
    /// ticked, unless every page would go.
    fn removals(&self) -> Vec<(PathBuf, Vec<String>)> {
        self.visible()
            .filter(|f| f.pages.iter().any(|&(n, _)| self.ticked(f, n)))
            .map(|f| (self.comics[f.comic].clone(), self.kept(f)))
            .filter(|(_, kept)| !kept.is_empty())
            .collect()
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<BadPagesOutcome> {
        self.poll();
        // Nothing for Tidy Up to show: go straight on.
        if self.tidy && self.run.is_none() && !self.stopped && self.findings.is_empty() && self.errors.is_empty() {
            return Some(BadPagesOutcome::Continue);
        }
        let title = if self.tidy { "Tidy Up: Bad Pages" } else { "Find Bad Pages" };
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
                    if !self.tidy
                        && let Some(o) = self.list(ui)
                    {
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
                if !self.tidy
                    && ui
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
        if self.tidy {
            return self.tidy_buttons(ui, removals);
        }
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

    /// Tidy Up's way on: remove the ticked pages, or don't. Closing the
    /// window stops tidying up.
    fn tidy_buttons(&self, ui: &mut egui::Ui, removals: Vec<(PathBuf, Vec<String>)>) -> Option<BadPagesOutcome> {
        ui.weak("Untick pages that aren't really bad to keep them.");
        let mut outcome = None;
        ui.horizontal(|ui| {
            let checking = self.run.is_some();
            let label = match removals.len() {
                1 => "Remove from 1 Comic and Continue".to_owned(),
                n => format!("Remove from {n} Comics and Continue"),
            };
            let remove = ui
                .add_enabled(!checking && !removals.is_empty(), egui::Button::new(label))
                .on_hover_text("Rewrites these comics without the ticked pages; originals are moved to the Trash")
                .on_disabled_hover_text(if checking { "Wait for every comic to be checked" } else { "No pages are ticked" });
            if remove.clicked() {
                outcome = Some(BadPagesOutcome::Remove(removals));
            }
            let skip = ui.add_enabled(!checking, egui::Button::new("Continue Without Removing"));
            if skip.clicked() {
                outcome = Some(BadPagesOutcome::Continue);
            }
            if ui.button("Stop Tidying").on_hover_text("The comics stay on To Tidy").clicked() {
                outcome = Some(BadPagesOutcome::Close);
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
                // The page editor saves on its own, which Tidy Up waits for no job to do.
                if !self.tidy
                    && ui.small_button("Edit Pages…").on_hover_text("Open it in the page editor with its bad pages removed").clicked()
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
            let every_page = self.kept(finding).is_empty();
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
        assert_eq!(d.kept(&d.findings[1]), ["01.jpg", "02.jpg"]);
        assert!(d.kept(&d.findings[0]).is_empty(), "every page is bad, so it's left alone");
        assert_eq!(d.removals(), [(PathBuf::from("/c/b.cbz"), vec!["01.jpg".to_owned(), "02.jpg".to_owned()])]);

        // Not really bad: kept.
        d.unticked.insert((PathBuf::from("/c/b.cbz"), "zz.jpg".to_owned()));
        assert_eq!(d.kept(&d.findings[1]), ["01.jpg", "02.jpg", "zz.jpg"]);
        assert!(d.removals().is_empty());

        d.set_known(Vec::new(), &ctx);
        assert!(d.findings.is_empty(), "forgotten");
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
