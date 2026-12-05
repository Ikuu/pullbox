//! The page editor: a comic's pages as thumbnails, to remove pages (scanner
//! credits, adverts), choose the cover and change their order. Pages can be
//! added to the bad page list, and ones that look like a page on it are
//! marked.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Align2, Color32, Rect, RichText, Sense, Stroke, TextStyle, Vec2, pos2, vec2};

use super::widgets::{loading, paint_badge};
use crate::archive::{self, CbzReader};
use crate::bad_pages::{self, BadPage, Fingerprint, NewBadPage};
use crate::theme;

/// Thumbnails are decoded at twice their size, for HiDPI screens, which is
/// also the size bad pages are fingerprinted at.
const TILE: Vec2 = vec2(112.0, 168.0);
const CAPTION_HEIGHT: f32 = 20.0;
const TILE_GAP: f32 = 12.0;
const PREVIEW_WIDTH: f32 = 380.0;
/// The largest preview decoded, in pixels.
const PREVIEW_MAX: u32 = 1600;
const LOADER_THREADS: usize = 4;

pub enum PageEditorOutcome {
    /// Keep these pages, in this order; the first is the cover.
    Save { path: PathBuf, pages: Vec<String> },
    Cancel,
    /// Add these pages to the bad page list. `errors` says which pages
    /// couldn't be added, and why.
    MarkBad { pages: Vec<NewBadPage>, errors: Vec<String> },
}

struct Page {
    name: String,
    removed: bool,
    /// The bad page it looks like, if any.
    bad: Option<i64>,
}

impl Page {
    fn new(name: &str) -> Self {
        Self { name: name.to_owned(), removed: false, bad: None }
    }
}

/// A decoded image for a page, or `None` if it couldn't be decoded.
type Loaded = (String, Option<egui::ColorImage>);

/// A page's thumbnail and fingerprint, or `None` if it couldn't be decoded.
type LoadedThumbnail = (String, Option<(egui::ColorImage, Fingerprint)>);

/// A page read to be added to the bad page list, or why it couldn't be.
type Marked = Result<NewBadPage, String>;

pub struct PageEditor {
    path: PathBuf,
    pages: Vec<Page>,
    original: Vec<String>,
    selected: HashSet<String>,
    /// The page last clicked: shown in the preview, and where Shift+click
    /// selects from.
    focus: Option<String>,
    thumbnails: HashMap<String, Option<egui::TextureHandle>>,
    thumbnail_results: Receiver<LoadedThumbnail>,
    /// What each page looks like, from its thumbnail.
    fingerprints: HashMap<String, Fingerprint>,
    /// The bad page list.
    known: Vec<BadPage>,
    /// Remove pages that look like bad pages as soon as they're seen.
    remove_bad: bool,
    /// Pages being added to the bad page list, read in the background.
    marking: usize,
    marked: (Sender<Marked>, Receiver<Marked>),
    /// Pages read and ready to be added, and those that couldn't be.
    marked_pages: Vec<NewBadPage>,
    marked_errors: Vec<String>,
    previews: HashMap<String, Option<egui::TextureHandle>>,
    /// Previews being decoded.
    previews_loading: HashSet<String>,
    preview_results: Receiver<Loaded>,
    /// Where preview threads send their results.
    preview_requests: Sender<Loaded>,
    /// Stops the loaders once the editor is closed.
    closed: Arc<AtomicBool>,
}

impl Drop for PageEditor {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

impl PageEditor {
    /// Opens the comic at `path`. `known` is the bad page list; pages that
    /// look like one are marked, and removed too if `remove_bad`.
    pub fn open(path: &Path, ctx: &egui::Context, known: Vec<BadPage>, remove_bad: bool) -> anyhow::Result<Self> {
        let names = archive::page_names(path)?;
        if names.is_empty() {
            anyhow::bail!("{} has no pages", path.display());
        }
        let closed = Arc::new(AtomicBool::new(false));
        let thumbnail_results = load_thumbnails(path, &names, ctx, &closed);
        let (preview_requests, preview_results) = channel();
        Ok(Self {
            path: path.to_path_buf(),
            pages: names.iter().map(|name| Page::new(name)).collect(),
            original: names,
            selected: HashSet::new(),
            focus: None,
            thumbnails: HashMap::new(),
            thumbnail_results,
            fingerprints: HashMap::new(),
            known,
            remove_bad,
            marking: 0,
            marked: channel(),
            marked_pages: Vec::new(),
            marked_errors: Vec::new(),
            previews: HashMap::new(),
            previews_loading: HashSet::new(),
            preview_results,
            preview_requests,
            closed,
        })
    }

    fn has_changes(&self) -> bool {
        self.pages.iter().any(|p| p.removed) || self.pages.iter().map(|p| &p.name).ne(self.original.iter())
    }

    fn kept(&self) -> Vec<String> {
        self.pages.iter().filter(|p| !p.removed).map(|p| p.name.clone()).collect()
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<PageEditorOutcome> {
        self.poll(ctx);
        let screen = ctx.content_rect().size();
        let width = (screen.x * 0.9).clamp(640.0, 1240.0);
        let height = (screen.y * 0.85 - 140.0).max(320.0);

        let modal = egui::Modal::new(egui::Id::new("page_editor")).show(ctx, |ui| {
            ui.set_width(width);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.horizontal(|ui| {
                ui.heading("Edit Pages");
                let name = self.path.file_name().unwrap_or_default().to_string_lossy();
                ui.label(RichText::new(name).weak());
            });
            ui.separator();
            self.toolbar(ui);
            ui.add_space(4.0);
            ui.horizontal_top(|ui| {
                // The separator between the panes would otherwise grow to
                // the height of the screen.
                ui.set_height(height);
                let grid_width = ui.available_width() - PREVIEW_WIDTH - 16.0;
                let top_down = egui::Layout::top_down(egui::Align::Min);
                ui.allocate_ui_with_layout(vec2(grid_width, height), top_down, |ui| {
                    egui::ScrollArea::vertical().id_salt("pages").auto_shrink(false).show(ui, |ui| self.grid(ui));
                });
                ui.separator();
                ui.allocate_ui_with_layout(vec2(PREVIEW_WIDTH, height), top_down, |ui| {
                    ui.set_width(PREVIEW_WIDTH);
                    self.preview(ui, height);
                });
            });
            ui.separator();
            self.buttons(ui)
        });
        self.keyboard(ctx);

        // Clicking outside or pressing Escape mustn't lose changes.
        if modal.should_close() && !self.has_changes() {
            return Some(PageEditorOutcome::Cancel);
        }
        if modal.inner.is_none() && self.marking == 0 && !(self.marked_pages.is_empty() && self.marked_errors.is_empty()) {
            let pages = std::mem::take(&mut self.marked_pages);
            let errors = std::mem::take(&mut self.marked_errors);
            return Some(PageEditorOutcome::MarkBad { pages, errors });
        }
        modal.inner
    }

    /// Replaces the bad page list, e.g. once pages have been added to it.
    pub fn set_known(&mut self, known: Vec<BadPage>) {
        self.known = known;
        self.rematch();
    }

    /// Notes which pages look like bad pages.
    fn rematch(&mut self) {
        for page in &mut self.pages {
            page.bad = self.fingerprints.get(&page.name).and_then(|f| bad_pages::best_match(&self.known, f)).map(|b| b.id);
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let load = |ctx: &egui::Context, (name, image): Loaded| {
            let texture = image.map(|image| ctx.load_texture(format!("page:{name}"), image, Default::default()));
            (name, texture)
        };
        while let Ok((name, loaded)) = self.thumbnail_results.try_recv() {
            let (image, fingerprint) = loaded.unzip();
            if let Some(fingerprint) = fingerprint {
                let bad = bad_pages::best_match(&self.known, &fingerprint).map(|b| b.id);
                if let Some(page) = self.pages.iter_mut().find(|p| p.name == name) {
                    page.bad = bad;
                    page.removed |= bad.is_some() && self.remove_bad;
                }
                self.fingerprints.insert(name.clone(), fingerprint);
            }
            let (name, texture) = load(ctx, (name, image));
            self.thumbnails.insert(name, texture);
        }
        while let Ok(marked) = self.marked.1.try_recv() {
            self.marking -= 1;
            match marked {
                Ok(page) => self.marked_pages.push(page),
                Err(e) => self.marked_errors.push(e),
            }
        }
        while let Ok(loaded) = self.preview_results.try_recv() {
            let (name, texture) = load(ctx, loaded);
            self.previews_loading.remove(&name);
            self.previews.insert(name, texture);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let selected = self.selected.len();
        ui.horizontal(|ui| {
            let one = selected == 1;
            let not_cover = self.pages.first().is_some_and(|p| !self.selected.contains(&p.name));
            if ui
                .add_enabled(one && not_cover, egui::Button::new("Make Cover"))
                .on_hover_text("Move the selected page to the front")
                .on_disabled_hover_text("Select one page that isn't already the cover")
                .clicked()
            {
                self.move_selected_to_front();
            }
            if ui.add_enabled(selected > 0, egui::Button::new("Move Earlier")).clicked() {
                self.move_selected(-1);
            }
            if ui.add_enabled(selected > 0, egui::Button::new("Move Later")).clicked() {
                self.move_selected(1);
            }
            let all_removed = selected > 0 && self.pages.iter().filter(|p| self.selected.contains(&p.name)).all(|p| p.removed);
            let label = if all_removed { "Keep" } else { "Remove" };
            if ui
                .add_enabled(selected > 0, egui::Button::new(label))
                .on_hover_text("Remove or keep the selected pages (Delete)")
                .clicked()
            {
                self.toggle_removed();
            }
            ui.separator();
            if ui
                .add_enabled(selected > 0 && self.marking == 0, egui::Button::new("Mark as Bad"))
                .on_hover_text(
                    "Remove the selected pages and add them to the bad page list, \
                     so Find Bad Pages finds them in other comics",
                )
                .clicked()
            {
                self.mark_selected_bad(ui.ctx());
            }
            let unremoved_bad = self.pages.iter().filter(|p| p.bad.is_some() && !p.removed).count();
            if ui
                .add_enabled(unremoved_bad > 0, egui::Button::new("Remove Bad Pages"))
                .on_hover_text("Remove the pages that look like ones on the bad page list")
                .on_disabled_hover_text("No pages look like ones on the bad page list")
                .clicked()
            {
                for page in self.pages.iter_mut().filter(|p| p.bad.is_some()) {
                    page.removed = true;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak("Drag pages to reorder them. Ctrl+click or Shift+click selects more than one.");
            });
        });
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        let columns = (((ui.available_width() + TILE_GAP) / (TILE.x + TILE_GAP)).floor() as usize).max(1);
        let mut kept_number = 0;
        let numbers: Vec<Option<usize>> = self
            .pages
            .iter()
            .map(|p| {
                (!p.removed).then(|| {
                    kept_number += 1;
                    kept_number
                })
            })
            .collect();

        let mut clicked = None;
        let mut dropped = None;
        ui.spacing_mut().item_spacing = vec2(TILE_GAP, TILE_GAP);
        for row in (0..self.pages.len()).collect::<Vec<_>>().chunks(columns) {
            ui.horizontal(|ui| {
                for &i in row {
                    let response = self.tile(ui, i, numbers[i]);
                    if response.clicked() {
                        clicked = Some(i);
                    }
                    if let Some(name) = response.dnd_release_payload::<String>() {
                        // Before or after the page dropped on, by which half it's on.
                        let after = ui.ctx().pointer_latest_pos().is_some_and(|p| p.x > response.rect.center().x);
                        dropped = Some(((*name).clone(), i + usize::from(after)));
                    }
                }
            });
        }
        if clicked.is_some() || dropped.is_some() {
            // The pages were drawn before the change; show it straight away.
            ui.ctx().request_repaint();
        }
        if let Some(i) = clicked {
            let modifiers = ui.input(|input| input.modifiers);
            self.click(i, modifiers);
        }
        if let Some((name, to)) = dropped {
            self.drop_page(&name, to);
        }
    }

    fn tile(&self, ui: &mut egui::Ui, i: usize, number: Option<usize>) -> egui::Response {
        let page = &self.pages[i];
        let (rect, response) = ui.allocate_exact_size(TILE + vec2(0.0, CAPTION_HEIGHT), Sense::click_and_drag());
        response.dnd_set_drag_payload(page.name.clone());
        let response = match page.bad.and_then(|id| self.known.iter().find(|b| b.id == id)) {
            Some(bad) => response.on_hover_text(format!("{}\nLooks like a bad page marked in {}", page.name, bad.label)),
            None => response.on_hover_text(&page.name),
        };
        if !ui.is_rect_visible(rect) {
            return response;
        }

        let visuals = ui.visuals();
        let palette = theme::palette();
        let painter = ui.painter();
        let selected = self.selected.contains(&page.name);
        if selected {
            painter.rect_filled(rect.expand(4.0), 6.0, visuals.selection.bg_fill);
        } else if response.hovered() {
            painter.rect_filled(rect.expand(4.0), 6.0, visuals.widgets.hovered.weak_bg_fill);
        }

        let image_area = Rect::from_min_size(rect.min, TILE);
        let image_rect = match self.thumbnails.get(&page.name) {
            Some(Some(texture)) => {
                let fitted = fit(texture.size_vec2(), image_area);
                let tint = if page.removed { Color32::from_white_alpha(70) } else { Color32::WHITE };
                egui::Image::from_texture(texture).tint(tint).paint_at(ui, fitted);
                fitted
            }
            Some(None) => {
                let area = image_area.shrink(8.0);
                painter.rect_filled(area, 3.0, visuals.faint_bg_color);
                let font = TextStyle::Small.resolve(ui.style());
                painter.text(area.center(), Align2::CENTER_CENTER, "Can't show\nthis page", font, palette.neutral);
                area
            }
            None => {
                let area = image_area.shrink(8.0);
                painter.rect_filled(area, 3.0, visuals.faint_bg_color);
                area
            }
        };
        if page.removed {
            let stroke = Stroke::new(3.0, palette.negative);
            painter.line_segment([image_rect.left_top(), image_rect.right_bottom()], stroke);
            painter.line_segment([image_rect.right_top(), image_rect.left_bottom()], stroke);
        }

        let font = TextStyle::Small.resolve(ui.style());
        if number == Some(1) {
            let pos = image_rect.left_top() + vec2(4.0, 4.0);
            paint_badge(painter, pos, Align2::LEFT_TOP, "Cover", font.clone(), palette.selection_fg, palette.selection_bg);
        }
        if page.bad.is_some() {
            let pos = image_rect.right_top() + vec2(-4.0, 4.0);
            paint_badge(painter, pos, Align2::RIGHT_TOP, "Bad", font.clone(), palette.selection_fg, palette.negative);
        }
        let (caption, color) = match number {
            Some(n) => (n.to_string(), if selected { visuals.selection.stroke.color } else { visuals.text_color() }),
            None => ("Removed".to_owned(), palette.negative),
        };
        painter.text(pos2(rect.center().x, rect.bottom() - 2.0), Align2::CENTER_BOTTOM, caption, font, color);

        // Where a dragged page would go.
        if response.dnd_hover_payload::<String>().is_some()
            && let Some(pointer) = ui.ctx().pointer_latest_pos()
        {
            let x = if pointer.x > rect.center().x { rect.right() + TILE_GAP / 2.0 } else { rect.left() - TILE_GAP / 2.0 };
            painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(3.0, palette.focus));
        }
        response
    }

    fn preview(&mut self, ui: &mut egui::Ui, height: f32) {
        let Some(name) = self.focus.clone() else {
            ui.add_space(height / 2.0 - 10.0);
            ui.vertical_centered(|ui| ui.weak("Click a page to see it here"));
            return;
        };
        self.request_preview(&name, ui.ctx());
        // Room for the caption below: a gap, the file name and "Will be
        // removed", each after the usual spacing. Kept the same whether or
        // not the page is removed, so the window doesn't change size.
        let spacing = ui.spacing().item_spacing.y;
        let caption_height = 4.0
            + ui.text_style_height(&TextStyle::Small)
            + ui.text_style_height(&TextStyle::Body)
            + 3.0 * spacing;
        let area = vec2(PREVIEW_WIDTH, height - caption_height);
        match self.previews.get(&name) {
            Some(Some(texture)) => {
                let (rect, _) = ui.allocate_exact_size(area, Sense::hover());
                egui::Image::from_texture(texture).paint_at(ui, fit(texture.size_vec2(), rect));
            }
            Some(None) => {
                ui.allocate_ui(area, |ui| ui.colored_label(theme::palette().neutral, "This page can't be shown."));
            }
            None => {
                ui.allocate_ui(area, |ui| loading(ui, "Loading page…"));
            }
        }
        ui.add_space(4.0);
        if let Some(page) = self.pages.iter().find(|p| p.name == name) {
            // One line, however long the name: a wrapped name would push the
            // window taller.
            ui.add(egui::Label::new(RichText::new(&page.name).small()).truncate());
            // One line at most, for the same reason.
            let palette = theme::palette();
            match (page.removed, page.bad.is_some()) {
                (true, true) => ui.colored_label(palette.negative, "A bad page: will be removed"),
                (true, false) => ui.colored_label(palette.negative, "Will be removed"),
                (false, true) => ui.colored_label(palette.neutral, "Looks like a bad page"),
                (false, false) => return,
            };
        }
    }

    /// Decodes a page at preview size in the background, unless it's
    /// already shown or loading. Only a few previews are kept.
    fn request_preview(&mut self, name: &str, ctx: &egui::Context) {
        if self.previews.contains_key(name) || !self.previews_loading.insert(name.to_owned()) {
            return;
        }
        if self.previews.len() >= 12 {
            self.previews.clear();
        }
        let (path, name, tx, ctx) = (self.path.clone(), name.to_owned(), self.preview_requests.clone(), ctx.clone());
        std::thread::spawn(move || {
            let bytes = CbzReader::open(&path).and_then(|mut reader| reader.read(&name));
            let _ = tx.send((name, bytes.ok().and_then(|b| decode(&b, PREVIEW_MAX))));
            ctx.request_repaint();
        });
    }

    fn buttons(&mut self, ui: &mut egui::Ui) -> Option<PageEditorOutcome> {
        let kept = self.pages.iter().filter(|p| !p.removed).count();
        let removed = self.pages.len() - kept;
        let mut outcome = None;
        ui.horizontal(|ui| {
            let mut summary = format!("{kept} pages");
            if removed > 0 {
                summary += &format!(", {removed} to be removed");
            }
            ui.label(summary);
            // Always there, so the row doesn't change height when it's needed.
            if ui.add_enabled(self.has_changes(), egui::Button::new("Undo All")).clicked() {
                self.pages = self.original.iter().map(|name| Page::new(name)).collect();
                self.rematch();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_save = self.has_changes() && kept > 0;
                let save = ui
                    .add_enabled(can_save, egui::Button::new("Save"))
                    .on_disabled_hover_text(if kept == 0 { "A comic needs at least one page" } else { "Nothing has changed" });
                if save.clicked() {
                    outcome = Some(PageEditorOutcome::Save { path: self.path.clone(), pages: self.kept() });
                }
                if ui.button("Cancel").clicked() {
                    outcome = Some(PageEditorOutcome::Cancel);
                }
                ui.weak("The original is moved to the Trash.");
            });
        });
        outcome
    }

    fn keyboard(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (delete, select_all) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                i.modifiers.command && i.key_pressed(egui::Key::A),
            )
        });
        if delete && !self.selected.is_empty() {
            self.toggle_removed();
        }
        if select_all {
            self.selected = self.pages.iter().map(|p| p.name.clone()).collect();
        }
        if delete || select_all {
            ctx.request_repaint();
        }
    }

    // ----- editing -----

    fn click(&mut self, i: usize, modifiers: egui::Modifiers) {
        let name = self.pages[i].name.clone();
        let anchor = self.focus.as_ref().and_then(|f| self.pages.iter().position(|p| &p.name == f));
        match anchor {
            Some(anchor) if modifiers.shift => {
                let (from, to) = (anchor.min(i), anchor.max(i));
                if !modifiers.command {
                    self.selected.clear();
                }
                self.selected.extend(self.pages[from..=to].iter().map(|p| p.name.clone()));
                return;
            }
            _ if modifiers.command => {
                if !self.selected.remove(&name) {
                    self.selected.insert(name.clone());
                }
            }
            _ => self.selected = HashSet::from([name.clone()]),
        }
        self.focus = Some(name);
    }

    /// Removes the selected pages and reads them in the background to add
    /// them to the bad page list, apart from ones that already look like a
    /// page on it.
    fn mark_selected_bad(&mut self, ctx: &egui::Context) {
        let mut to_read = Vec::new();
        for page in self.pages.iter_mut().filter(|p| self.selected.contains(&p.name)) {
            page.removed = true;
            if page.bad.is_none() {
                let number = self.original.iter().position(|n| *n == page.name).map_or(0, |i| i + 1);
                to_read.push((page.name.clone(), number));
            }
        }
        self.marking += to_read.len();
        let (path, tx, ctx) = (self.path.clone(), self.marked.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut reader = CbzReader::open(&path);
            for (name, number) in to_read {
                let page = match &mut reader {
                    Ok(reader) => reader.read(&name).and_then(|bytes| NewBadPage::from_page(&bytes, &path, number)),
                    Err(e) => Err(anyhow::anyhow!("{e:#}")),
                };
                let _ = tx.send(page.map_err(|e| format!("{name}: {e:#}")));
                ctx.request_repaint();
            }
        });
    }

    fn toggle_removed(&mut self) {
        let selected: Vec<&mut Page> = self.pages.iter_mut().filter(|p| self.selected.contains(&p.name)).collect();
        let remove = !selected.iter().all(|p| p.removed);
        for page in selected {
            page.removed = remove;
        }
    }

    fn move_selected_to_front(&mut self) {
        let (mut moved, rest): (Vec<Page>, Vec<Page>) =
            std::mem::take(&mut self.pages).into_iter().partition(|p| self.selected.contains(&p.name));
        for page in &mut moved {
            // A removed page can't be the cover.
            page.removed = false;
        }
        moved.extend(rest);
        self.pages = moved;
    }

    /// Moves each selected page one place earlier (-1) or later (1),
    /// keeping a selected run together.
    fn move_selected(&mut self, step: isize) {
        let indices: Vec<usize> = if step < 0 { (1..self.pages.len()).collect() } else { (0..self.pages.len().saturating_sub(1)).rev().collect() };
        for i in indices {
            let j = i.checked_add_signed(step).expect("within bounds");
            let (this, other) = (&self.pages[i].name, &self.pages[j].name);
            if self.selected.contains(this) && !self.selected.contains(other) {
                self.pages.swap(i, j);
            }
        }
    }

    /// Moves the page `name` to before what is now position `to`.
    fn drop_page(&mut self, name: &str, to: usize) {
        let Some(from) = self.pages.iter().position(|p| p.name == name) else { return };
        let page = self.pages.remove(from);
        let to = if from < to { to - 1 } else { to };
        self.pages.insert(to.min(self.pages.len()), page);
    }
}

/// Scales `image` to fit `area`, centred.
fn fit(image: Vec2, area: Rect) -> Rect {
    let scale = (area.width() / image.x).min(area.height() / image.y);
    Rect::from_center_size(area.center(), image * scale)
}

fn decode(bytes: &[u8], max: u32) -> Option<egui::ColorImage> {
    let image = image::load_from_memory(bytes).ok()?;
    let image = if image.width() > max || image.height() > max { image.thumbnail(max, max) } else { image };
    Some(color_image(&image))
}

fn color_image(image: &image::DynamicImage) -> egui::ColorImage {
    let rgba = image.to_rgba8();
    egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], &rgba)
}

/// Loads every page's thumbnail and fingerprint on a few background
/// threads, in page order.
fn load_thumbnails(path: &Path, names: &[String], ctx: &egui::Context, closed: &Arc<AtomicBool>) -> Receiver<LoadedThumbnail> {
    let (tx, rx) = channel();
    let names: Arc<[String]> = names.into();
    for worker in 0..LOADER_THREADS {
        let (path, names, tx, ctx, closed) = (path.to_path_buf(), Arc::clone(&names), tx.clone(), ctx.clone(), Arc::clone(closed));
        std::thread::spawn(move || {
            let mut reader = CbzReader::open(&path).ok();
            for name in names.iter().skip(worker).step_by(LOADER_THREADS) {
                if closed.load(Ordering::Relaxed) {
                    return;
                }
                let bytes = reader.as_mut().and_then(|r| r.read(name).ok());
                let image = bytes.and_then(|b| image::load_from_memory(&b).ok());
                let loaded = image.map(|image| {
                    let fingerprint = Fingerprint::of(&image);
                    (color_image(&bad_pages::shrink(&image)), fingerprint)
                });
                if tx.send((name.clone(), loaded)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(names: &[&str]) -> PageEditor {
        let (_, thumbnail_results) = channel();
        let (preview_requests, preview_results) = channel();
        PageEditor {
            path: PathBuf::from("test.cbz"),
            pages: names.iter().map(|n| Page::new(n)).collect(),
            original: names.iter().map(|n| (*n).to_owned()).collect(),
            selected: HashSet::new(),
            focus: None,
            thumbnails: HashMap::new(),
            thumbnail_results,
            fingerprints: HashMap::new(),
            known: Vec::new(),
            remove_bad: false,
            marking: 0,
            marked: channel(),
            marked_pages: Vec::new(),
            marked_errors: Vec::new(),
            previews: HashMap::new(),
            previews_loading: HashSet::new(),
            preview_results,
            preview_requests,
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    fn order(editor: &PageEditor) -> Vec<&str> {
        editor.pages.iter().map(|p| p.name.as_str()).collect()
    }

    fn select(editor: &mut PageEditor, names: &[&str]) {
        editor.selected = names.iter().map(|n| (*n).to_owned()).collect();
    }

    #[test]
    fn moves_pages_by_dragging() {
        let mut e = editor(&["a", "b", "c", "d"]);
        e.drop_page("a", 3);
        assert_eq!(order(&e), ["b", "c", "a", "d"]);
        e.drop_page("d", 0);
        assert_eq!(order(&e), ["d", "b", "c", "a"]);
        e.drop_page("b", 4);
        assert_eq!(order(&e), ["d", "c", "a", "b"]);
    }

    #[test]
    fn moves_a_selected_run_together() {
        let mut e = editor(&["a", "b", "c", "d"]);
        select(&mut e, &["b", "c"]);
        e.move_selected(-1);
        assert_eq!(order(&e), ["b", "c", "a", "d"]);
        e.move_selected(-1);
        assert_eq!(order(&e), ["b", "c", "a", "d"], "already at the front");
        e.move_selected(1);
        e.move_selected(1);
        assert_eq!(order(&e), ["a", "d", "b", "c"]);
    }

    #[test]
    fn removing_and_choosing_the_cover() {
        let mut e = editor(&["credits", "cover", "p1"]);
        select(&mut e, &["credits"]);
        e.toggle_removed();
        assert!(e.has_changes());
        select(&mut e, &["cover"]);
        e.move_selected_to_front();
        assert_eq!(e.kept(), ["cover", "p1"]);

        select(&mut e, &["credits"]);
        e.toggle_removed();
        assert_eq!(e.kept(), ["cover", "credits", "p1"]);
        assert!(e.has_changes(), "still reordered");
    }

    /// Where the editor's window is once it has settled.
    fn window_rect(ctx: &egui::Context, editor: &mut PageEditor) -> Rect {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 850.0))),
            ..Default::default()
        };
        for _ in 0..4 {
            let mut output = ctx.run_ui(input.clone(), |ui| {
                editor.show(ui.ctx());
            });
            output.textures_delta.clear();
        }
        ctx.memory(|m| m.area_rect(egui::Id::new("page_editor"))).expect("the editor was shown")
    }

    #[test]
    fn the_window_keeps_its_size_as_pages_are_picked_and_removed() {
        let ctx = egui::Context::default();
        theme::apply_for_test(&ctx);
        let long = "a very long page file name that would wrap onto several lines if it were allowed to.jpg";
        let mut e = editor(&[long, "b"]);
        let nothing_picked = window_rect(&ctx, &mut e);

        let image = egui::ColorImage::filled([60, 90], Color32::GRAY);
        e.previews.insert(long.to_owned(), Some(ctx.load_texture("page", image, Default::default())));
        e.click(0, egui::Modifiers::NONE);
        assert_eq!(window_rect(&ctx, &mut e), nothing_picked, "a page picked");

        e.toggle_removed();
        assert_eq!(window_rect(&ctx, &mut e), nothing_picked, "a page removed, with Undo All");

        e.previews.clear();
        e.previews_loading.insert(long.to_owned());
        assert_eq!(window_rect(&ctx, &mut e), nothing_picked, "a preview loading");
    }

    #[test]
    fn marks_pages_that_look_like_bad_pages() {
        let mut e = editor(&["cover", "p1", "credits"]);
        let credits = Fingerprint::of(&image::DynamicImage::new_rgb8(30, 45));
        e.fingerprints.insert("credits".into(), credits);
        e.set_known(vec![BadPage { id: 7, fingerprint: credits, label: String::new(), thumbnail: Vec::new() }]);
        assert_eq!(e.pages.iter().map(|p| p.bad).collect::<Vec<_>>(), [None, None, Some(7)]);
        assert!(!e.has_changes(), "marked, but not removed");

        e.set_known(Vec::new());
        assert!(e.pages.iter().all(|p| p.bad.is_none()), "forgotten");
    }

    #[test]
    fn shift_click_selects_a_range() {
        let mut e = editor(&["a", "b", "c", "d"]);
        e.click(1, egui::Modifiers::NONE);
        e.click(3, egui::Modifiers::SHIFT);
        let mut selected: Vec<_> = e.selected.iter().map(String::as_str).collect();
        selected.sort_unstable();
        assert_eq!(selected, ["b", "c", "d"]);
    }
}
