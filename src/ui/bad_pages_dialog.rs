//! The Bad Pages window: keeps the bad page list, and looks through comics
//! for pages that look like ones on it (scanner credits, adverts). It isn't
//! modal, so comics it lists can be opened in the library while it stays
//! up. Every page found is ticked; untick one that isn't really bad to keep
//! it.
//!
//! Tidy Up uses it too, for just the comics being tidied, shown as a review
//! instead: every comic is listed, and the one picked shows all its pages,
//! with those that look like bad pages marked to be removed. Any page can
//! be removed or kept, and marked as bad to look for it in the others too.
//!
//! Every page has to be decoded to be fingerprinted, which takes a while, so
//! fingerprints are kept in the library database until their comic changes.
//! Checking again, or after adding to the list, only reads new comics, and
//! the window opens with what's found in comics checked before, reading none.

mod selection;
mod window;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};

use egui::{RichText, Sense, Vec2, vec2};
use rayon::prelude::*;

use super::page_tiles::{self, Marked, PageImages, PagePicks, TILE_GAP, TileLook};
use super::widgets::loading;
use crate::archive::{self, Format};
use crate::bad_pages::{self, BadPage, NewBadPage, PageFingerprint};
use crate::library::{ComicRecord, Database, FileStamp, file_stamp};
use crate::theme;
use crate::util::{natural_cmp, run_worker};

/// Most comics fingerprinted at once. Decoding pages is the slow part, but
/// the library is often on a network share, where many reads just queue up.
const MAX_PARALLEL: usize = 8;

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
    /// Stop removing pages, after the current comic.
    StopRemoving,
    /// Tidy Up: go on without removing anything.
    Continue,
    /// Take this page off the bad page list.
    Forget(i64),
    /// Add these pages to the bad page list. `errors` says which pages
    /// couldn't be added, and why.
    MarkBad { pages: Vec<NewBadPage>, errors: Vec<String> },
}

/// Which comics are looked through.
#[derive(Clone, Copy, PartialEq)]
pub enum Check {
    /// Every comic, reading the ones that haven't been checked before.
    All,
    /// Only ones checked before, whose fingerprints are in the database. No
    /// comics are read until the user asks for the rest to be checked.
    Known,
}

/// What removing bad pages did.
#[derive(Clone, Copy)]
pub struct Removed {
    pub comics: usize,
    pub failed: usize,
    pub stopped: bool,
}

/// What the window shows.
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Found,
    List,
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

/// A comic, and its fingerprints or why it can't be read. By path, as `comics`
/// can change while they're looked through.
type ScanResult = (PathBuf, Result<Scanned, String>);

struct Run {
    check: Check,
    results: Receiver<ScanResult>,
    stop: Arc<AtomicBool>,
}

pub struct BadPagesDialog {
    /// What's being checked, e.g. "the whole library".
    scope: String,
    /// The CBZs being checked.
    comics: Vec<PathBuf>,
    /// The index of each of `comics`.
    indices: HashMap<PathBuf, usize>,
    /// Keep `comics` as the library's are, or those in this folder, as it
    /// changes. Tidy Up's stay as picked.
    follows: Option<Option<PathBuf>>,
    /// Comics were added, whose fingerprints the database may have.
    recall: bool,
    /// CBRs left out: their pages can't be removed.
    cbr_count: usize,
    db_path: PathBuf,
    /// What to look through once there are bad pages to look for.
    check: Check,
    known: Vec<BadPage>,
    tab: Tab,
    /// The bad page whose comics are shown; `None` shows what's found of them all.
    picked: Option<i64>,
    /// What removing pages last did, until there's something newer to say.
    removed: Option<Removed>,
    /// Pictures of the bad pages, by ID; `None` if one can't be shown.
    pictures: HashMap<i64, Option<egui::TextureHandle>>,
    scanned: HashMap<usize, Scanned>,
    findings: Vec<Finding>,
    /// Comics that couldn't be read.
    errors: Vec<(PathBuf, String)>,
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
    pub fn new(scope: String, comics: Vec<(PathBuf, Format)>, known: Vec<BadPage>, check: Check, db_path: PathBuf, ctx: &egui::Context) -> Self {
        let mut dialog = Self {
            scope,
            comics: Vec::new(),
            indices: HashMap::new(),
            follows: None,
            recall: false,
            cbr_count: 0,
            db_path,
            check,
            known,
            // Checking comics is to see what's found; otherwise, the list.
            tab: if check == Check::All { Tab::Found } else { Tab::List },
            picked: None,
            removed: None,
            pictures: HashMap::new(),
            scanned: HashMap::new(),
            findings: Vec::new(),
            errors: Vec::new(),
            run: None,
            stopped: false,
            removing: HashSet::new(),
            unticked: HashSet::new(),
            added: HashSet::new(),
            order: Vec::new(),
            names: HashMap::new(),
            review: None,
            picked_comic: false,
            marking: 0,
            marked: channel(),
            marked_pages: Vec::new(),
            marked_errors: Vec::new(),
        };
        dialog.set_comics(comics);
        if !dialog.known.is_empty() {
            dialog.start(check, ctx);
        }
        dialog
    }

    /// Keeps to the comics in the library, or in `folder`, as they change.
    pub fn following(mut self, folder: Option<PathBuf>) -> Self {
        self.follows = Some(folder);
        self
    }

    /// Replaces the comics, keeping what's known of those there already.
    fn set_comics(&mut self, comics: Vec<(PathBuf, Format)>) {
        self.cbr_count = comics.iter().filter(|(_, format)| *format == Format::Cbr).count();
        let comics: Vec<PathBuf> = comics.into_iter().filter(|(_, format)| *format == Format::Cbz).map(|(path, _)| path).collect();
        if comics == self.comics {
            return;
        }
        let indices: HashMap<PathBuf, usize> = comics.iter().enumerate().map(|(i, path)| (path.clone(), i)).collect();
        let old = std::mem::replace(&mut self.comics, comics);
        let moved = |i: usize| indices.get(&old[i]).copied();
        self.scanned = std::mem::take(&mut self.scanned).into_iter().filter_map(|(i, scanned)| Some((moved(i)?, scanned))).collect();
        self.names = std::mem::take(&mut self.names).into_iter().filter_map(|(i, names)| Some((moved(i)?, names))).collect();
        self.review = self.review.take().and_then(|review| Some(Review { comic: moved(review.comic)?, ..review }));
        self.errors.retain(|(path, _)| indices.contains_key(path));
        self.order = (0..self.comics.len()).collect();
        self.order.sort_by(|&a, &b| natural_cmp(&file_name(&self.comics[a]), &file_name(&self.comics[b])));
        self.recall = self.comics.iter().any(|path| !self.indices.contains_key(path));
        self.indices = indices;
        self.refind();
    }

    /// Looks through the comics that haven't been yet.
    fn start(&mut self, check: Check, ctx: &egui::Context) {
        if let Some(run) = &self.run {
            run.stop.store(true, Ordering::Relaxed);
        }
        if check == Check::All {
            self.errors.clear();
        }
        self.stopped = false;
        self.recall = false;

        let (tx, results) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let comics: Vec<PathBuf> =
            self.comics.iter().enumerate().filter(|(i, _)| !self.scanned.contains_key(i)).map(|(_, path)| path.clone()).collect();
        let (db_path, ctx, halt) = (self.db_path.clone(), ctx.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            match check {
                Check::All => read_comics(&comics, &db_path, tx, &halt, &ctx),
                Check::Known => recall_comics(comics, &db_path, tx, &halt),
            }
            // The results have ended, which is noticed on the next frame.
            ctx.request_repaint();
        });
        self.run = Some(Run { check, results, stop });
    }

    /// Stops looking through comics, keeping what's been found.
    fn stop(&mut self) {
        if let Some(run) = self.run.take() {
            run.stop.store(true, Ordering::Relaxed);
        }
        self.stopped = true;
    }

    /// How many comics have been looked through, or couldn't be.
    fn checked(&self) -> usize {
        self.scanned.len() + self.errors.len()
    }

    /// Replaces the bad page list, e.g. once pages have been added to it or
    /// forgotten. Comics already checked are compared with it straight away.
    pub fn set_known(&mut self, known: Vec<BadPage>, ctx: &egui::Context) {
        let never_checked = self.known.is_empty() && self.run.is_none() && self.checked() == 0;
        self.known = known;
        self.pictures.retain(|id, _| self.known.iter().any(|b| b.id == *id));
        self.picked = self.picked.filter(|id| self.known.iter().any(|b| b.id == *id));
        if never_checked && !self.known.is_empty() {
            self.start(self.check, ctx);
        } else {
            self.refind();
        }
    }

    /// Forgets what was found in comics that have changed since, such as
    /// ones whose bad pages were just removed. If it follows the library,
    /// adds comics that are new to it and drops ones that are gone.
    pub fn library_changed(&mut self, comics: &[ComicRecord]) {
        self.forget_changed(comics);
        if let Some(folder) = &self.follows {
            let inside = comics.iter().filter(|c| folder.as_ref().is_none_or(|f| c.path.starts_with(f)));
            let comics = inside.map(|c| (c.path.clone(), c.format)).collect();
            self.set_comics(comics);
        }
    }

    fn forget_changed(&mut self, comics: &[ComicRecord]) {
        let stamps: HashMap<&Path, FileStamp> = comics.iter().map(|c| (c.path.as_path(), (c.size, c.modified))).collect();
        let mut changed: HashSet<usize> = self
            .scanned
            .iter()
            .filter(|(i, scanned)| stamps.get(self.comics[**i].as_path()) != Some(&scanned.stamp))
            .map(|(i, _)| *i)
            .collect();
        changed.extend(self.names.iter().filter_map(|(&i, result)| {
            let (stamp, _) = result.as_ref().ok()?;
            (stamps.get(self.comics[i].as_path()) != Some(stamp)).then_some(i)
        }));
        if changed.is_empty() {
            return;
        }
        for i in changed {
            self.scanned.remove(&i);
            self.names.remove(&i);
            if self.review.as_ref().is_some_and(|r| r.comic == i) {
                self.review = None;
            }
            self.added.retain(|(path, _)| *path != self.comics[i]);
            // Pages kept while others were removed are still wanted.
            if !self.removing.contains(&self.comics[i]) {
                self.unticked.retain(|(path, _)| *path != self.comics[i]);
            }
        }
        self.refind();
    }

    /// Removing bad pages has finished, or couldn't be started. Comics that
    /// weren't changed are listed again.
    pub fn removal_ended(&mut self, removed: Option<Removed>, ctx: &egui::Context) {
        self.removing.clear();
        self.removed = removed;
        // The fingerprints of the pages they kept are known.
        if removed.is_some() && self.run.is_none() {
            self.start(Check::Known, ctx);
        }
    }

    fn poll(&mut self) {
        let Some(run) = &self.run else { return };
        let check = run.check;
        let mut arrived = Vec::new();
        let ended = loop {
            match run.results.try_recv() {
                Ok(result) => arrived.push(result),
                Err(e) => break e == TryRecvError::Disconnected,
            }
        };
        for (path, result) in arrived {
            // Gone from the library since.
            let Some(&i) = self.indices.get(&path) else { continue };
            self.errors.retain(|(failed, _)| *failed != path);
            match result {
                Ok(scanned) => {
                    self.scanned.insert(i, scanned);
                    if let Some(finding) = self.find(i) {
                        let at = self.findings.partition_point(|f| self.comic_order(f.comic, i).is_lt());
                        self.findings.insert(at, finding);
                    }
                }
                Err(e) => self.errors.push((path, e)),
            }
        }
        let all = self.checked() >= self.comics.len();
        if ended || all {
            self.run = None;
            self.stopped = check == Check::All && !all;
            self.errors.sort_by(|a, b| natural_cmp(&a.0.to_string_lossy(), &b.0.to_string_lossy()));
        }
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
                ui.weak(format!("{} of {total} comics checked…", self.checked()));
                if ui.small_button("Stop Checking").clicked() {
                    self.stop();
                }
            } else if self.known.is_empty() {
                ui.weak("The bad page list is empty");
            } else {
                let found = self.order.iter().filter(|&&i| self.findings.iter().any(|f| f.comic == i)).count();
                let checked = if self.stopped { format!("Stopped after {} of {total}", self.checked()) } else { crate::tidy::count(total) };
                ui.weak(format!("{checked} checked, {found} with pages that look like bad pages"));
            }
        });
        let text = if self.known.is_empty() {
            "Look through the pages for ones that shouldn't be there, such as scanner credits or adverts. \
             Select them and click Mark as Bad to remove them, and to look for them in the other comics and next time."
        } else {
            "Pages that look like ones on the bad page list are marked to be removed. Look through the pages to check: \
             press Space or R on a page to remove or keep it, or select pages and click Mark as Bad to look for them in the other comics too."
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
        let mut hovered = None;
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
                                if response.hovered() {
                                    hovered = Some(name);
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
        let mut switched = Vec::new();
        if page_tiles::remove_key_pressed(ui) {
            if let Some(name) = hovered {
                review.picks.point_at(name);
            }
            switched.extend(names.iter().filter(|n| review.picks.contains(n)));
        }
        if let Some(name) = toggled {
            let remove = !to_remove.contains(&name);
            self.set_removed(comic, &name, remove);
            ui.ctx().request_repaint();
        }
        if !switched.is_empty() {
            let remove = !switched.iter().all(|n| to_remove.contains(*n));
            for name in switched {
                self.set_removed(comic, name, remove);
            }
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
                .on_hover_text("Remove or keep the selected pages (Space, R or Delete)")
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
        ui.label(RichText::new("Point at a page and press Space or R, or double-click it, to remove or keep it. Ctrl+click or Shift+click selects more than one.").small().weak());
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

/// Fingerprints `comics`, several at once.
fn read_comics(comics: &[PathBuf], db_path: &Path, tx: Sender<ScanResult>, stop: &AtomicBool, ctx: &egui::Context) {
    // Without the database, every comic is just read again.
    let db = Database::open(db_path).ok().map(Mutex::new);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(MAX_PARALLEL));
    let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() else { return };
    pool.install(|| {
        comics.par_iter().for_each_with(tx, |tx, path| {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let result = match run_worker(|| scan(path, db.as_ref(), stop)) {
                Ok(Some(scanned)) => Ok(scanned),
                Ok(None) => return,
                Err(e) => Err(format!("{e:#}")),
            };
            let _ = tx.send((path.clone(), result));
            ctx.request_repaint();
        });
    });
}

/// Sends the fingerprints the database has of `comics` as they are now, as
/// far as the library knows. The comics themselves aren't touched.
fn recall_comics(comics: Vec<PathBuf>, db_path: &Path, tx: Sender<ScanResult>, stop: &AtomicBool) {
    let comics: HashSet<PathBuf> = comics.into_iter().collect();
    let recalled = Database::open(db_path).and_then(|db| {
        db.each_page_fingerprints(|path, stamp, pages| {
            if comics.contains(path) {
                let _ = tx.send((path.to_path_buf(), Ok(Scanned { stamp, pages })));
            }
            !stop.load(Ordering::Relaxed)
        })
    });
    if let Err(e) = recalled {
        // They're listed as not checked, and can be.
        eprintln!("page fingerprints: {e:#}");
    }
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
        let mut d = BadPagesDialog::new("test".into(), comics, Vec::new(), Check::All, PathBuf::from("/nonexistent/library.db"), ctx);
        assert!(d.run.is_none());
        assert_eq!((d.comics.len(), d.cbr_count), (2, 1));
        d.scanned.insert(0, Scanned { stamp: (1, 1), pages: vec![page("01.jpg", 0), page("02.jpg", 1), page("zz.jpg", 2)] });
        d.scanned.insert(1, Scanned { stamp: (1, 1), pages: vec![page("01.jpg", 2)] });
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
        let mut d = BadPagesDialog::new("test".into(), comics, Vec::new(), Check::All, PathBuf::from("/nonexistent/library.db"), &ctx);
        assert!(d.removals().is_empty());
        d.names.insert(0, Ok(((1, 1), vec!["01.jpg".into(), "02.jpg".into(), "credits.jpg".into()])));
        d.set_removed(0, "credits.jpg", true);
        assert_eq!(d.removals(), [(PathBuf::from("/c/new.cbz"), ((1, 1), vec!["01.jpg".to_owned(), "02.jpg".to_owned()]))]);
    }

    #[test]
    fn space_or_r_removes_the_page_pointed_at() {
        let ctx = egui::Context::default();
        theme::apply_for_test(&ctx);
        let mut d = dialog(&ctx);
        let names: Vec<String> = ["01.jpg", "02.jpg", "zz.jpg"].map(str::to_owned).to_vec();
        d.names.insert(0, Ok(((1, 1), names)));
        d.review = Some(Review { comic: 0, images: Some(PageImages::empty(Path::new("/c/b.cbz"))), picks: PagePicks::default() });
        d.picked_comic = true;
        let size = vec2(1200.0, 800.0);
        let draw = |d: &mut BadPagesDialog, events: Vec<egui::Event>| {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                d.review(ui, size);
            });
            output.textures_delta.clear();
            output.shapes.iter().find_map(|clipped| match &clipped.shape {
                // The caption below the first page.
                egui::Shape::Text(text) if text.galley.text() == "1" => Some(text.visual_bounding_rect().center()),
                _ => None,
            })
        };
        let event = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        let press = |d: &mut BadPagesDialog, key| {
            draw(d, vec![event(key, true)]);
            draw(d, vec![event(key, false)]);
        };
        draw(&mut d, Vec::new());
        let first = draw(&mut d, Vec::new()).expect("the first page is shown");

        // Pointed at, without clicking it.
        draw(&mut d, vec![egui::Event::PointerMoved(first)]);
        draw(&mut d, vec![event(egui::Key::Space, true)]);
        assert_eq!(d.to_remove(0), HashSet::from(["01.jpg"]));
        // Another press without a release is what holding it down sends.
        draw(&mut d, vec![event(egui::Key::Space, true)]);
        assert_eq!(d.to_remove(0), HashSet::from(["01.jpg"]), "held down");
        draw(&mut d, vec![event(egui::Key::Space, false)]);
        press(&mut d, egui::Key::R);
        assert!(d.to_remove(0).is_empty(), "kept again");

        // One of several selected: all of them.
        d.review.as_mut().unwrap().picks.selected = HashSet::from(["01.jpg".to_owned(), "zz.jpg".to_owned()]);
        press(&mut d, egui::Key::R);
        assert_eq!(d.to_remove(0), HashSet::from(["01.jpg", "zz.jpg"]));

        // Not pointing at a page: the ones selected.
        draw(&mut d, vec![egui::Event::PointerMoved(egui::pos2(1.0, 1.0))]);
        press(&mut d, egui::Key::Space);
        assert!(d.to_remove(0).is_empty());

        // Clicking a page leaves the keys working.
        let button = |pressed| egui::Event::PointerButton { pos: first, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        draw(&mut d, vec![egui::Event::PointerMoved(first), button(true)]);
        draw(&mut d, vec![button(false)]);
        press(&mut d, egui::Key::Space);
        assert_eq!(d.to_remove(0), HashSet::from(["01.jpg"]));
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

    #[test]
    fn opens_with_what_is_known_without_reading_comics() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let summary = || crate::archive::Summary { format: Format::Cbz, page_count: 2, recompressible_pages: 0, comic_info: None };
        // None of these exist, so reading one would be an error.
        let paths = ["/c/checked.cbz", "/c/changed.cbz", "/c/new.cbz"].map(PathBuf::from);
        let mut db = Database::open(&db_path).unwrap();
        let records: Vec<ComicRecord> = paths.iter().map(|path| ComicRecord::from_summary(path.clone(), 5, 7, 0, summary())).collect();
        db.apply_changes(&records, &[]).unwrap();
        let pages = [page("01.jpg", 0), page("02.jpg", 2)];
        db.set_page_fingerprints(&paths[0], (5, 7), &pages).unwrap();
        db.set_page_fingerprints(&paths[1], (5, 6), &pages).unwrap();

        let ctx = egui::Context::default();
        let known = vec![BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() }];
        let comics = paths.iter().map(|path| (path.clone(), Format::Cbz)).collect();
        let mut d = BadPagesDialog::new("test".into(), comics, known, Check::Known, db_path, &ctx);
        while d.run.is_some() {
            d.poll();
        }
        assert!(d.errors.is_empty());
        assert_eq!(d.scanned.keys().copied().collect::<Vec<_>>(), [0], "not the one that changed since");
        assert_eq!(d.findings.len(), 1);
        assert_eq!(d.removal_counts(), (1, 1));

        // Asked for, the rest are read, and only those.
        d.start(Check::All, &ctx);
        while d.run.is_some() {
            d.poll();
        }
        assert_eq!((d.scanned.len(), d.errors.len()), (1, 2));
    }

    #[test]
    fn comics_whose_removal_failed_are_listed_again() {
        let ctx = egui::Context::default();
        let mut d = dialog(&ctx);
        d.set_known(vec![BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() }], &ctx);
        d.removing.insert(PathBuf::from("/c/b.cbz"));
        assert_eq!((d.visible().count(), d.removal_counts()), (1, (0, 0)));
        d.removal_ended(None, &ctx);
        assert_eq!((d.visible().count(), d.removal_counts()), (2, (1, 1)));
    }

    /// The texts shown in the window, and where.
    fn texts(d: &mut BadPagesDialog, ctx: &egui::Context, removing: Option<(usize, usize)>) -> Vec<(String, egui::Rect)> {
        let mut found = Vec::new();
        for _ in 0..3 {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0)));
            let job = removing.map(|(done, total)| super::super::JobStatus {
                title: "Removing bad pages",
                done,
                total,
                current: "b.cbz",
                comic: None,
                cancelling: false,
            });
            let mut output = ctx.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |ui| {
                let ctx = ui.ctx().clone();
                d.show(&ctx, job);
            });
            output.textures_delta.clear();
            found = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_owned(), text.visual_bounding_rect())),
                    _ => None,
                })
                .collect();
        }
        found
    }

    #[test]
    fn the_window_shows_the_removal_and_what_it_did() {
        let ctx = egui::Context::default();
        theme::apply_for_test(&ctx);
        let mut d = dialog(&ctx);
        d.set_known(vec![BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() }], &ctx);
        let has = |texts: &[(String, egui::Rect)], text: &str| texts.iter().any(|(t, _)| t == text);
        assert!(has(&texts(&mut d, &ctx, None), "Remove 1 Page"));

        d.removing.insert(PathBuf::from("/c/b.cbz"));
        let shown = texts(&mut d, &ctx, Some((0, 1)));
        for text in ["Removing (0/1)", "Removing bad pages 0/1", "b.cbz", "Stop Removing"] {
            assert!(has(&shown, text), "no “{text}” in {shown:?}");
        }
        assert!(!has(&shown, "Remove 1 Page"));

        d.removal_ended(Some(Removed { comics: 1, failed: 2, stopped: false }), &ctx);
        let shown = texts(&mut d, &ctx, None);
        assert!(has(&shown, "Removed bad pages from 1 comic. 2 couldn't be changed."), "{shown:?}");
    }

    #[test]
    fn the_bad_page_list_lines_up() {
        let ctx = egui::Context::default();
        theme::apply_for_test(&ctx);
        let mut d = dialog(&ctx);
        let bad = |id| BadPage { id, fingerprint: fingerprint(2), label: "a long name for a comic, ".repeat(id as usize), thumbnail: Vec::new() };
        d.set_known((1..=7).map(bad).collect(), &ctx);
        d.tab = Tab::List;
        let shown = texts(&mut d, &ctx, None);
        let mut rows: Vec<(f32, usize)> = Vec::new();
        for (_, rect) in shown.iter().filter(|(t, _)| t == "Forget") {
            match rows.iter_mut().find(|(top, _)| (*top - rect.top()).abs() < 0.5) {
                Some((_, count)) => *count += 1,
                None => rows.push((rect.top(), 1)),
            }
        }
        // As many as fit across, then the rest: not each lower than the last.
        assert!(rows.len() <= 2 && rows[0].1 >= 4, "{rows:?}");
    }

    #[test]
    fn the_window_follows_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.db");
        let record = |path: &str| {
            let summary = crate::archive::Summary { format: Format::Cbz, page_count: 2, recompressible_pages: 0, comic_info: None };
            ComicRecord::from_summary(PathBuf::from(path), 5, 7, 0, summary)
        };
        let before = [record("/c/b.cbz"), record("/c/gone.cbz"), record("/c/z.cbz")];
        // One before the rest, one renamed so its pages are known, one elsewhere.
        let after = [record("/c/a new.cbz"), record("/c/b.cbz"), record("/c/renamed.cbz"), record("/c/z.cbz"), record("/other/d.cbz")];
        let mut db = Database::open(&db_path).unwrap();
        db.apply_changes(&after, &[]).unwrap();
        for path in ["/c/b.cbz", "/c/renamed.cbz", "/c/z.cbz"] {
            db.set_page_fingerprints(Path::new(path), (5, 7), &[page("01.jpg", 0), page("02.jpg", 2)]).unwrap();
        }

        let ctx = egui::Context::default();
        theme::apply_for_test(&ctx);
        let known = vec![BadPage { id: 1, fingerprint: fingerprint(2), label: String::new(), thumbnail: Vec::new() }];
        let comics = before.iter().map(|c| (c.path.clone(), c.format)).collect();
        let mut d = BadPagesDialog::new("test".into(), comics, known, Check::Known, db_path, &ctx).following(Some("/c".into()));
        let found = |d: &BadPagesDialog| d.findings.iter().map(|f| d.comics[f.comic].display().to_string()).collect::<Vec<_>>();
        // The library changes before the results are taken in.
        d.library_changed(&after);
        while d.run.is_some() {
            d.poll();
        }
        assert_eq!(found(&d), ["/c/b.cbz", "/c/z.cbz"]);
        assert_eq!(d.comics.len(), 4, "not the one in another folder, or the one that's gone");

        texts(&mut d, &ctx, None);
        while d.run.is_some() {
            d.poll();
        }
        assert_eq!(found(&d), ["/c/b.cbz", "/c/renamed.cbz", "/c/z.cbz"]);
        let shown = texts(&mut d, &ctx, None);
        assert!(shown.iter().any(|(t, _)| t == "Check 1 Comic"), "the new one, read only when asked for: {shown:?}");
        assert!(d.errors.is_empty());
    }
}
