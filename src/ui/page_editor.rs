//! The page editor: a comic's pages as thumbnails, to remove pages (scanner
//! credits, adverts), choose the cover and change their order. Pages can be
//! added to the bad page list, and ones that look like a page on it are
//! marked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{RichText, Sense, Stroke, pos2, vec2};

use super::page_tiles::{self, Marked, PageImages, PagePicks, TILE_GAP, TileLook};
use crate::archive;
use crate::bad_pages::{self, BadPage, Fingerprint, NewBadPage};
use crate::theme;

const PREVIEW_WIDTH: f32 = 380.0;

pub enum PageEditorOutcome {
    /// Keep these pages, in this order; the first is the cover.
    Save { path: PathBuf, stamp: crate::library::FileStamp, pages: Vec<String> },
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

pub struct PageEditor {
    stamp: crate::library::FileStamp,
    path: PathBuf,
    pages: Vec<Page>,
    original: Vec<String>,
    picks: PagePicks,
    images: PageImages,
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
}

impl PageEditor {
    /// Opens the comic at `path`. `known` is the bad page list; pages that
    /// look like one are marked, and removed too if `remove_bad`.
    pub fn open(path: &Path, ctx: &egui::Context, known: Vec<BadPage>, remove_bad: bool) -> anyhow::Result<Self> {
        let stamp = crate::convert::version(path)?;
        let names = archive::page_names(path)?;
        if names.is_empty() {
            anyhow::bail!("{} has no pages", path.display());
        }
        Ok(Self {
            stamp,
            path: path.to_path_buf(),
            pages: names.iter().map(|name| Page::new(name)).collect(),
            images: PageImages::load(path, &names, ctx),
            original: names,
            picks: PagePicks::default(),
            fingerprints: HashMap::new(),
            known,
            remove_bad,
            marking: 0,
            marked: channel(),
            marked_pages: Vec::new(),
            marked_errors: Vec::new(),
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
        for (name, fingerprint) in self.images.poll(ctx) {
            let bad = bad_pages::best_match(&self.known, &fingerprint).map(|b| b.id);
            if let Some(page) = self.pages.iter_mut().find(|p| p.name == name) {
                page.bad = bad;
                page.removed |= bad.is_some() && self.remove_bad;
            }
            self.fingerprints.insert(name, fingerprint);
        }
        while let Ok(marked) = self.marked.1.try_recv() {
            self.marking -= 1;
            match marked {
                Ok(page) => self.marked_pages.push(page),
                Err(e) => self.marked_errors.push(e),
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let selected = self.picks.selected.len();
        ui.horizontal(|ui| {
            let one = selected == 1;
            let not_cover = self.pages.first().is_some_and(|p| !self.picks.contains(&p.name));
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
            let all_removed = selected > 0 && self.pages.iter().filter(|p| self.picks.contains(&p.name)).all(|p| p.removed);
            let label = if all_removed { "Keep" } else { "Remove" };
            if ui
                .add_enabled(selected > 0, egui::Button::new(label))
                .on_hover_text("Remove or keep the selected pages (Space, R or Delete)")
                .clicked()
            {
                self.toggle_removed();
            }
            ui.separator();
            if ui
                .add_enabled(selected > 0 && self.marking == 0, egui::Button::new("Mark as Bad"))
                .on_hover_text(
                    "Remove the selected pages and add them to the bad page list, \
                     so they can be found in other comics",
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
                ui.weak("Space or R removes a page. Drag to reorder. Ctrl/Shift+click selects more.");
            });
        });
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
        let columns = page_tiles::columns(ui.available_width());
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
        let mut hovered = None;
        ui.spacing_mut().item_spacing = vec2(TILE_GAP, TILE_GAP);
        for row in (0..self.pages.len()).collect::<Vec<_>>().chunks(columns) {
            ui.horizontal(|ui| {
                for &i in row {
                    let response = self.tile(ui, i, numbers[i]);
                    if response.clicked() {
                        clicked = Some(i);
                    }
                    if response.hovered() {
                        hovered = Some(i);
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
        if page_tiles::remove_key_pressed(ui) {
            if let Some(i) = hovered {
                self.picks.point_at(&self.pages[i].name);
            }
            self.toggle_removed();
            ui.ctx().request_repaint();
        }
    }

    fn tile(&self, ui: &mut egui::Ui, i: usize, number: Option<usize>) -> egui::Response {
        let page = &self.pages[i];
        let look = TileLook {
            selected: self.picks.contains(&page.name),
            removed: page.removed,
            cover: number == Some(1),
            bad: page.bad.and_then(|id| self.known.iter().find(|b| b.id == id)).map(|b| b.label.as_str()),
            number,
        };
        let response = self.images.tile(ui, &page.name, &look, Sense::click_and_drag());
        response.dnd_set_drag_payload(page.name.clone());

        // Where a dragged page would go.
        if response.dnd_hover_payload::<String>().is_some()
            && let Some(pointer) = ui.ctx().pointer_latest_pos()
        {
            let rect = response.rect;
            let x = if pointer.x > rect.center().x { rect.right() + TILE_GAP / 2.0 } else { rect.left() - TILE_GAP / 2.0 };
            ui.painter().line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(3.0, theme::palette().focus));
        }
        response
    }

    fn preview(&mut self, ui: &mut egui::Ui, height: f32) {
        let focus = self.picks.focus.clone();
        let palette = theme::palette();
        // One line at most, so the window doesn't change size.
        let status = focus.as_ref().and_then(|name| self.pages.iter().find(|p| p.name == *name)).and_then(|page| {
            match (page.removed, page.bad.is_some()) {
                (true, true) => Some((palette.negative, "A bad page: will be removed")),
                (true, false) => Some((palette.negative, "Will be removed")),
                (false, true) => Some((palette.neutral, "Looks like a bad page")),
                (false, false) => None,
            }
        });
        self.images.preview(ui, focus.as_deref(), PREVIEW_WIDTH, height, status);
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
                    outcome = Some(PageEditorOutcome::Save { stamp: self.stamp, path: self.path.clone(), pages: self.kept() });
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
        if delete && !self.picks.selected.is_empty() {
            self.toggle_removed();
        }
        if select_all {
            self.picks.selected = self.pages.iter().map(|p| p.name.clone()).collect();
        }
        if delete || select_all {
            ctx.request_repaint();
        }
    }

    // ----- editing -----

    fn click(&mut self, i: usize, modifiers: egui::Modifiers) {
        let names: Vec<&str> = self.pages.iter().map(|p| p.name.as_str()).collect();
        self.picks.click(&names, i, modifiers);
    }

    /// Removes the selected pages and reads them in the background to add
    /// them to the bad page list, apart from ones that already look like a
    /// page on it.
    fn mark_selected_bad(&mut self, ctx: &egui::Context) {
        let mut to_read = Vec::new();
        for page in self.pages.iter_mut().filter(|p| self.picks.contains(&p.name)) {
            page.removed = true;
            if page.bad.is_none() {
                let number = self.original.iter().position(|n| *n == page.name).map_or(0, |i| i + 1);
                to_read.push((page.name.clone(), number));
            }
        }
        self.marking += to_read.len();
        page_tiles::read_bad_pages(&self.path, to_read, self.marked.0.clone(), ctx);
    }

    fn toggle_removed(&mut self) {
        let selected: Vec<&mut Page> = self.pages.iter_mut().filter(|p| self.picks.contains(&p.name)).collect();
        let remove = !selected.iter().all(|p| p.removed);
        for page in selected {
            page.removed = remove;
        }
    }

    fn move_selected_to_front(&mut self) {
        let (mut moved, rest): (Vec<Page>, Vec<Page>) =
            std::mem::take(&mut self.pages).into_iter().partition(|p| self.picks.contains(&p.name));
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
            if self.picks.contains(this) && !self.picks.contains(other) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(names: &[&str]) -> PageEditor {
        PageEditor {
            stamp: (0, 0),
            path: PathBuf::from("test.cbz"),
            pages: names.iter().map(|n| Page::new(n)).collect(),
            original: names.iter().map(|n| (*n).to_owned()).collect(),
            picks: PagePicks::default(),
            images: PageImages::empty(Path::new("test.cbz")),
            fingerprints: HashMap::new(),
            known: Vec::new(),
            remove_bad: false,
            marking: 0,
            marked: channel(),
            marked_pages: Vec::new(),
            marked_errors: Vec::new(),
        }
    }

    fn order(editor: &PageEditor) -> Vec<&str> {
        editor.pages.iter().map(|p| p.name.as_str()).collect()
    }

    fn select(editor: &mut PageEditor, names: &[&str]) {
        editor.picks.selected = names.iter().map(|n| (*n).to_owned()).collect();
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
    fn window_rect(ctx: &egui::Context, editor: &mut PageEditor) -> egui::Rect {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 850.0))),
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

        let image = egui::ColorImage::filled([60, 90], egui::Color32::GRAY);
        e.images.set_preview(long, Some(ctx.load_texture("page", image, Default::default())));
        e.click(0, egui::Modifiers::NONE);
        assert_eq!(window_rect(&ctx, &mut e), nothing_picked, "a page picked");

        e.toggle_removed();
        assert_eq!(window_rect(&ctx, &mut e), nothing_picked, "a page removed, with Undo All");

        e.images.set_preview_loading(long);
        assert_eq!(window_rect(&ctx, &mut e), nothing_picked, "a preview loading");
    }

    #[test]
    fn space_removes_the_page_pointed_at() {
        let ctx = egui::Context::default();
        theme::apply_for_test(&ctx);
        let mut e = editor(&["a", "b"]);
        let draw = |e: &mut PageEditor, events: Vec<egui::Event>| {
            let screen_rect = Some(egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 850.0)));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
                e.show(ui.ctx());
            });
            output.textures_delta.clear();
            output.shapes.iter().find_map(|clipped| match &clipped.shape {
                // The caption below the second page.
                egui::Shape::Text(text) if text.galley.text() == "2" => Some(text.visual_bounding_rect().center()),
                _ => None,
            })
        };
        let key = |pressed| egui::Event::Key { key: egui::Key::Space, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
        for _ in 0..3 {
            draw(&mut e, Vec::new());
        }
        let second = draw(&mut e, Vec::new()).expect("the second page is shown");
        draw(&mut e, vec![egui::Event::PointerMoved(second)]);
        draw(&mut e, vec![key(true)]);
        assert_eq!(e.kept(), ["a"]);
        draw(&mut e, vec![key(false)]);
        draw(&mut e, vec![key(true)]);
        assert_eq!(e.kept(), ["a", "b"], "kept again");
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
        let mut selected: Vec<_> = e.picks.selected.iter().map(String::as_str).collect();
        selected.sort_unstable();
        assert_eq!(selected, ["b", "c", "d"]);
    }
}
