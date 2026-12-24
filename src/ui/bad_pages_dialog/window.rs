//! The Bad Pages window itself: a tab with the comics they've been found in,
//! and one with the bad page list.

use egui::{Align, Layout, Rect, Stroke, StrokeKind};

use super::super::tidy_window::{JobStatus, working_progress};
use super::super::widgets::{section, selectable_value, window_header};
use super::*;

/// A bad page's picture in the list, and the space it takes with the lines
/// and button below. Every one takes the same, so they line up.
const LIST_PICTURE: Vec2 = vec2(140.0, 210.0);
const LIST_CELL: Vec2 = vec2(152.0, 288.0);
const LIST_GAP: f32 = 12.0;
/// The picture beside each page found, and the one shown by hovering over it.
const MATCH_PICTURE: Vec2 = vec2(28.0, 42.0);
const LARGE_PICTURE: Vec2 = vec2(160.0, 240.0);
/// Room for the separator and button at the bottom.
const FOOTER_HEIGHT: f32 = 44.0;

impl BadPagesDialog {
    /// `removing` is the job removing the pages found, while it runs.
    pub fn show(&mut self, ctx: &egui::Context, removing: Option<JobStatus>) -> Option<BadPagesOutcome> {
        self.poll();
        if self.recall && self.run.is_none() && !self.known.is_empty() {
            self.start(Check::Known, ctx);
        }
        let title = "Bad Pages";
        let mut outcome = None;
        let mut open = true;
        egui::Window::new(title)
            .title_bar(false)
            .default_size([860.0, 620.0])
            .min_size([620.0, 380.0])
            .show(ctx, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                open = !window_header(ui, title);
                if self.known.is_empty() && removing.is_none() {
                    empty_list(ui);
                } else {
                    outcome = self.contents(ui, removing.as_ref());
                }
            });
        if !open {
            outcome = Some(BadPagesOutcome::Close);
        }
        outcome
    }

    fn contents(&mut self, ui: &mut egui::Ui, removing: Option<&JobStatus>) -> Option<BadPagesOutcome> {
        ui.horizontal(|ui| {
            let found = match removing {
                Some(job) => format!("Removing ({}/{})", job.done, job.total),
                None => format!("Found ({})", self.visible().count()),
            };
            selectable_value(ui, &mut self.tab, Tab::Found, found);
            selectable_value(ui, &mut self.tab, Tab::List, format!("Bad Page List ({})", self.known.len()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(format!("Looking in {}", self.scope)).weak()).truncate());
            });
        });
        ui.separator();
        let size = vec2(ui.available_width(), (ui.available_height() - FOOTER_HEIGHT).max(200.0));
        let mut outcome = None;
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
            ui.set_min_size(size);
            outcome = match (self.tab, removing) {
                (Tab::Found, Some(job)) => {
                    working_progress(ui, ui.max_rect(), Some(job));
                    None
                }
                (Tab::Found, None) => {
                    let scroll = egui::ScrollArea::vertical().id_salt(("bad_pages_found", self.picked)).auto_shrink(false);
                    scroll.show(ui, |ui| self.found(ui)).inner
                }
                (Tab::List, _) => egui::ScrollArea::vertical().id_salt("bad_page_list").auto_shrink(false).show(ui, |ui| self.list(ui)).inner,
            };
        });
        ui.separator();
        self.footer(ui, removing).or(outcome)
    }

    /// How many comics have been checked, and a button to check the rest.
    fn status(&mut self, ui: &mut egui::Ui) {
        let total = self.comics.len();
        match self.run.as_ref().map(|run| run.check) {
            Some(Check::Known) => loading(ui, "Looking through comics checked before…"),
            Some(Check::All) => {
                ui.spinner();
                ui.label(format!("{} of {total} comics checked…", self.checked()));
                if ui.button("Stop").on_hover_text("Comics already checked are remembered, so you can carry on later").clicked() {
                    self.stop();
                }
            }
            None => {
                let left = total - self.scanned.len();
                if left == 0 {
                    ui.label(if total == 1 { "1 comic checked".to_owned() } else { format!("All {total} comics checked") });
                    return;
                }
                ui.label(format!("{} of {total} comics checked", self.scanned.len()));
                let label = match (left, self.errors.len()) {
                    // Only ones that couldn't be read are left.
                    (left, errors) if left == errors => "Try Again".to_owned(),
                    (1, _) => "Check 1 Comic".to_owned(),
                    (left, _) if left == total => format!("Check {left} Comics"),
                    (left, _) => format!("Check the Other {left}"),
                };
                let hover = "Every page of a comic is read the first time it's checked, which can take a while. \
                             You can stop and carry on later.";
                if ui.button(label).on_hover_text(hover).clicked() {
                    self.removed = None;
                    self.tab = Tab::Found;
                    self.start(Check::All, ui.ctx());
                }
            }
        }
    }

    /// How many comics each bad page was found in.
    fn found_in(&self) -> HashMap<i64, usize> {
        let mut found_in = HashMap::new();
        for finding in self.visible() {
            let ids: HashSet<i64> = finding.pages.iter().map(|(_, id)| *id).collect();
            for id in ids {
                *found_in.entry(id).or_default() += 1;
            }
        }
        found_in
    }

    /// The bad page list, as a grid of pictures.
    fn list(&mut self, ui: &mut egui::Ui) -> Option<BadPagesOutcome> {
        let found_in = self.found_in();
        let mut outcome = None;
        let mut picked = None;
        ui.add_space(6.0);
        ui.weak("Click a page to see the comics it was found in. To add to the list, select pages in the page editor and click Mark as Bad.");
        ui.add_space(8.0);
        ui.spacing_mut().item_spacing.x = LIST_GAP;
        let columns = (((ui.available_width() + LIST_GAP) / (LIST_CELL.x + LIST_GAP)).floor() as usize).max(1);
        for row in self.known.chunks(columns) {
            // From the top: in a centred row, each cell would be placed by
            // the height of the ones before it.
            ui.horizontal_top(|ui| {
                for bad in row {
                    let picture = picture(&mut self.pictures, bad, ui.ctx());
                    let count = found_in.get(&bad.id).copied().unwrap_or(0);
                    ui.allocate_ui_with_layout(LIST_CELL, Layout::top_down(Align::Center), |ui| {
                        ui.set_min_size(LIST_CELL);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let shown = show_picture(ui, picture.as_ref(), LIST_PICTURE).interact(Sense::click());
                        if shown.hovered() {
                            let stroke = Stroke::new(2.0, ui.visuals().selection.bg_fill);
                            ui.painter().rect_stroke(shown.rect.expand(3.0), 4.0, stroke, StrokeKind::Inside);
                        }
                        if shown.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("Marked in {}", bad.label)).clicked() {
                            picked = Some(bad.id);
                        }
                        ui.label(match count {
                            0 => "Not found".to_owned(),
                            1 => "In 1 comic".to_owned(),
                            n => format!("In {n} comics"),
                        });
                        ui.add(egui::Label::new(RichText::new(&bad.label).small().weak()).truncate());
                        let hover = "Take it off the bad page list. It's no longer looked for, and no comics are changed.";
                        if ui.small_button("Forget").on_hover_text(hover).clicked() {
                            outcome = Some(BadPagesOutcome::Forget(bad.id));
                        }
                    });
                }
            });
        }
        if picked.is_some() {
            self.picked = picked;
            self.tab = Tab::Found;
        }
        outcome
    }

    /// Which bad page's comics are shown, if they aren't all.
    fn picked_page(&mut self, ui: &mut egui::Ui) {
        let Some(bad) = self.known.iter().find(|b| Some(b.id) == self.picked) else { return };
        let picture = picture(&mut self.pictures, bad, ui.ctx());
        let mut all = false;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            page_picture(ui, picture.as_ref(), &format!("Marked in {}", bad.label));
            ui.label("Only comics with this page are shown.");
            all = ui.button("Show All").clicked();
        });
        if all {
            self.picked = None;
        }
    }

    /// The comics the page picked was found in, or any of them.
    fn found(&mut self, ui: &mut egui::Ui) -> Option<BadPagesOutcome> {
        let mut outcome = None;
        self.picked_page(ui);
        let shown = |id: i64| self.picked.is_none_or(|picked| picked == id);
        let comics: Vec<usize> = self.visible().filter(|f| f.pages.iter().any(|&(_, id)| shown(id))).map(|f| f.comic).collect();
        if let Some(removed) = self.removed {
            ui.add_space(8.0);
            let palette = theme::palette();
            ui.colored_label(if removed.failed > 0 { palette.neutral } else { palette.positive }, removed_text(removed));
        }
        ui.add_space(8.0);
        if comics.is_empty() {
            ui.weak(match (&self.run, self.scanned.len()) {
                (Some(_), _) => "None found yet…",
                (None, 0) => "No comics have been checked yet.",
                (None, n) if n < self.comics.len() => "No bad pages in the comics checked so far.",
                (None, _) => "No comics have pages like the ones on the list.",
            });
        }
        for comic in comics {
            let Some(finding) = self.findings.iter().find(|f| f.comic == comic) else { continue };
            let path = &self.comics[comic];
            let pages: Vec<(usize, String, bool, i64)> = finding
                .pages
                .iter()
                .filter(|&&(_, id)| self.picked.is_none_or(|picked| picked == id))
                .map(|&(n, id)| {
                    let name = self.scanned.get(&comic).map(|s| s.pages[n].name.clone()).unwrap_or_default();
                    (n, name, self.ticked(finding, n), id)
                })
                .collect();
            let every_page = self.kept(comic).is_empty();
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if let Some(o) = comic_link(ui, path) {
                    outcome = Some(o);
                }
                if ui.small_button("Edit Pages…").on_hover_text("Open it in the page editor with its bad pages removed").clicked() {
                    outcome = Some(BadPagesOutcome::EditPages(path.clone()));
                }
            });
            ui.indent(path, |ui| {
                // Its full height from the start, so everything in a row is
                // centred on the picture.
                let height = if self.picked.is_none() { MATCH_PICTURE.y } else { ui.spacing().interact_size.y };
                for (n, name, mut tick, id) in pages {
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), height), Layout::left_to_right(Align::Center), |ui| {
                        if ui.checkbox(&mut tick, "").on_hover_text("Remove this page").changed() {
                            let key = (path.clone(), name.clone());
                            if tick {
                                self.unticked.remove(&key);
                            } else {
                                self.unticked.insert(key);
                            }
                        }
                        // The one picked is shown at the top already.
                        if self.picked.is_none()
                            && let Some(bad) = self.known.iter().find(|b| b.id == id)
                        {
                            let picture = picture(&mut self.pictures, bad, ui.ctx());
                            page_picture(ui, picture.as_ref(), &format!("Looks like the bad page marked in {}", bad.label));
                        }
                        ui.label(format!("Page {}", n + 1));
                        ui.weak(name);
                    });
                }
                if every_page {
                    ui.colored_label(theme::palette().neutral, "Every page in it would go, so it's left alone.");
                }
            });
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
        if self.cbr_count > 0 {
            ui.add_space(8.0);
            ui.weak(match self.cbr_count {
                1 => "1 CBR comic is left out, as pages can't be removed from it. Convert it to CBZ first.".to_owned(),
                n => format!("{n} CBR comics are left out, as pages can't be removed from them. Convert them to CBZ first."),
            });
        }
        outcome
    }

    /// How many pages are to be removed, and from how many comics.
    pub(super) fn removal_counts(&self) -> (usize, usize) {
        self.visible()
            .filter(|f| !self.kept(f.comic).is_empty())
            .map(|f| self.to_remove(f.comic).len())
            .filter(|&pages| pages > 0)
            .fold((0, 0), |(pages, comics), n| (pages + n, comics + 1))
    }

    /// What's been checked, and a button to remove every page ticked,
    /// whichever bad page is picked.
    fn footer(&mut self, ui: &mut egui::Ui, removing: Option<&JobStatus>) -> Option<BadPagesOutcome> {
        let mut outcome = None;
        ui.horizontal(|ui| {
            self.status(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(job) = removing {
                    let stop = ui
                        .add_enabled(!job.cancelling, egui::Button::new("Stop Removing"))
                        .on_hover_text("Stops after the current comic. Comics already done stay as they are");
                    if stop.clicked() {
                        outcome = Some(BadPagesOutcome::StopRemoving);
                    }
                    return;
                }
                let label = match self.removal_counts() {
                    (0, _) => return,
                    (1, _) => "Remove 1 Page".to_owned(),
                    (pages, 1) => format!("Remove {pages} Pages from 1 Comic"),
                    (pages, comics) => format!("Remove {pages} Pages from {comics} Comics"),
                };
                let hover = "Rewrites these comics without the ticked pages, for every bad page on the list. \
                             The originals are moved to the Trash.";
                if ui.button(label).on_hover_text(hover).clicked() {
                    let removals = self.removals();
                    self.removing.extend(removals.iter().map(|(path, _)| path.clone()));
                    self.removed = None;
                    self.tab = Tab::Found;
                    outcome = Some(BadPagesOutcome::Remove(removals));
                }
            });
        });
        outcome
    }
}

fn removed_text(removed: Removed) -> String {
    let mut text = match removed.comics {
        0 => "No pages were removed.".to_owned(),
        1 => "Removed bad pages from 1 comic.".to_owned(),
        n => format!("Removed bad pages from {n} comics."),
    };
    match removed.failed {
        0 => {}
        1 => text += " 1 couldn't be changed.",
        n => text += &format!(" {n} couldn't be changed."),
    }
    if removed.stopped {
        text += " Stopped before the rest.";
    }
    text
}

/// A small picture of a bad page, shown larger with `text` by hovering over it.
fn page_picture(ui: &mut egui::Ui, texture: Option<&egui::TextureHandle>, text: &str) {
    show_picture(ui, texture, MATCH_PICTURE).on_hover_ui(|ui| {
        show_picture(ui, texture, LARGE_PICTURE);
        ui.label(text);
    });
}

fn empty_list(ui: &mut egui::Ui) {
    ui.add_space(12.0);
    ui.label("The bad page list is empty.");
    ui.add_space(6.0);
    ui.label(
        "Open a comic in the page editor (right-click it → Edit Pages…), select pages you don't want, \
         such as scanner credits or adverts, and click Mark as Bad. They're listed here, and pages that look the same \
         can be found in every comic, even if they've been resized or saved in another format.",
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

/// A picture fitted to `size`, in the middle of it.
fn show_picture(ui: &mut egui::Ui, texture: Option<&egui::TextureHandle>, size: Vec2) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    paint_picture(ui, texture, rect);
    response
}

fn paint_picture(ui: &egui::Ui, texture: Option<&egui::TextureHandle>, rect: Rect) {
    match texture {
        Some(texture) => {
            let size = texture.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            egui::Image::from_texture(texture).paint_at(ui, Rect::from_center_size(rect.center(), size * scale));
        }
        None => {
            ui.painter().rect_filled(rect, 2.0, ui.visuals().faint_bg_color);
        }
    }
}

/// The comic's file name as a link that shows it in the library.
fn comic_link(ui: &mut egui::Ui, path: &Path) -> Option<BadPagesOutcome> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let response = ui.link(RichText::new(name)).on_hover_text(format!("{}\nClick to show it in the library", path.display()));
    response.clicked().then(|| BadPagesOutcome::Show(path.to_path_buf()))
}
