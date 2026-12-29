//! A comic's pages as thumbnails: loading them in the background, drawing
//! them as tiles, a larger preview of one, and picking pages by clicking.
//! Used by the page editor and by Tidy Up's bad pages step.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Align2, Color32, Rect, RichText, Sense, Stroke, TextStyle, Vec2, pos2, vec2};

use super::widgets::{loading, paint_badge};
use crate::archive::CbzReader;
use crate::bad_pages::{self, Fingerprint, NewBadPage};
use crate::theme;
use crate::util::run_worker;

/// Thumbnails are decoded at twice their size, for HiDPI screens, which is
/// also the size bad pages are fingerprinted at.
pub const TILE: Vec2 = vec2(112.0, 168.0);
pub const CAPTION_HEIGHT: f32 = 20.0;
pub const TILE_GAP: f32 = 12.0;
/// The largest preview decoded, in pixels.
const PREVIEW_MAX: u32 = 1600;
const LOADER_THREADS: usize = 4;
/// Previews kept before they're all dropped.
const PREVIEWS_KEPT: usize = 12;

/// A decoded image for a page, or `None` if it couldn't be decoded.
type Loaded = (String, Option<egui::ColorImage>);

/// A page's thumbnail and fingerprint, or `None` if it couldn't be decoded.
type LoadedThumbnail = (String, Option<(egui::ColorImage, Fingerprint)>);

/// A page read to be added to the bad page list, or why it couldn't be.
pub type Marked = Result<NewBadPage, String>;

/// A comic's page thumbnails and previews, decoded in the background.
pub struct PageImages {
    path: PathBuf,
    thumbnails: HashMap<String, Option<egui::TextureHandle>>,
    thumbnail_results: Receiver<LoadedThumbnail>,
    previews: HashMap<String, Option<egui::TextureHandle>>,
    /// Previews being decoded.
    previews_loading: HashSet<String>,
    preview_results: Receiver<Loaded>,
    /// Where preview threads send their results.
    preview_requests: Sender<Loaded>,
    /// Stops the loaders once dropped.
    closed: Arc<AtomicBool>,
}

impl Drop for PageImages {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

impl PageImages {
    /// Starts loading the thumbnails of the pages `names` of the comic at `path`.
    pub fn load(path: &Path, names: &[String], ctx: &egui::Context) -> Self {
        let closed = Arc::new(AtomicBool::new(false));
        let thumbnail_results = load_thumbnails(path, names, ctx, &closed);
        let (preview_requests, preview_results) = channel();
        Self {
            path: path.to_path_buf(),
            thumbnails: HashMap::new(),
            thumbnail_results,
            previews: HashMap::new(),
            previews_loading: HashSet::new(),
            preview_results,
            preview_requests,
            closed,
        }
    }

    /// Nothing loaded, for tests.
    #[cfg(test)]
    pub fn empty(path: &Path) -> Self {
        let (_, thumbnail_results) = channel();
        let (preview_requests, preview_results) = channel();
        Self {
            path: path.to_path_buf(),
            thumbnails: HashMap::new(),
            thumbnail_results,
            previews: HashMap::new(),
            previews_loading: HashSet::new(),
            preview_results,
            preview_requests,
            closed: Arc::new(AtomicBool::new(false)),
        }
    }

    #[cfg(test)]
    pub fn set_preview(&mut self, name: &str, texture: Option<egui::TextureHandle>) {
        self.previews.insert(name.to_owned(), texture);
    }

    /// As if page `name`'s preview were still being decoded.
    #[cfg(test)]
    pub fn set_preview_loading(&mut self, name: &str) {
        self.previews.clear();
        self.previews_loading.insert(name.to_owned());
    }

    /// Takes in what's been decoded. Returns the fingerprints of the pages
    /// whose thumbnails just arrived.
    pub fn poll(&mut self, ctx: &egui::Context) -> Vec<(String, Fingerprint)> {
        let load = |ctx: &egui::Context, (name, image): Loaded| {
            let texture = image.map(|image| ctx.load_texture(format!("page:{name}"), image, Default::default()));
            (name, texture)
        };
        let mut fingerprints = Vec::new();
        while let Ok((name, loaded)) = self.thumbnail_results.try_recv() {
            let (image, fingerprint) = loaded.unzip();
            if let Some(fingerprint) = fingerprint {
                fingerprints.push((name.clone(), fingerprint));
            }
            let (name, texture) = load(ctx, (name, image));
            self.thumbnails.insert(name, texture);
        }
        while let Ok(loaded) = self.preview_results.try_recv() {
            let (name, texture) = load(ctx, loaded);
            self.previews_loading.remove(&name);
            self.previews.insert(name, texture);
        }
        fingerprints
    }

    /// Draws page `name` as a tile.
    pub fn tile(&self, ui: &mut egui::Ui, name: &str, look: &TileLook, sense: Sense) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(TILE + vec2(0.0, CAPTION_HEIGHT), sense);
        let response = match look.bad {
            Some(label) => response.on_hover_text(format!("{name}\nLooks like a bad page marked in {label}")),
            None => response.on_hover_text(name),
        };
        if !ui.is_rect_visible(rect) {
            return response;
        }

        let visuals = ui.visuals();
        let palette = theme::palette();
        let painter = ui.painter();
        if look.selected {
            painter.rect_filled(rect.expand(4.0), 6.0, visuals.selection.bg_fill);
        } else if response.hovered() {
            painter.rect_filled(rect.expand(4.0), 6.0, visuals.widgets.hovered.weak_bg_fill);
        }

        let image_area = Rect::from_min_size(rect.min, TILE);
        let image_rect = match self.thumbnails.get(name) {
            Some(Some(texture)) => {
                let fitted = fit(texture.size_vec2(), image_area);
                let tint = if look.removed { Color32::from_white_alpha(70) } else { Color32::WHITE };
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
        if look.removed {
            let stroke = Stroke::new(3.0, palette.negative);
            painter.line_segment([image_rect.left_top(), image_rect.right_bottom()], stroke);
            painter.line_segment([image_rect.right_top(), image_rect.left_bottom()], stroke);
        }

        let font = TextStyle::Small.resolve(ui.style());
        if look.cover {
            let pos = image_rect.left_top() + vec2(4.0, 4.0);
            paint_badge(painter, pos, Align2::LEFT_TOP, "Cover", font.clone(), palette.selection_fg, palette.selection_bg);
        }
        if look.bad.is_some() {
            let pos = image_rect.right_top() + vec2(-4.0, 4.0);
            paint_badge(painter, pos, Align2::RIGHT_TOP, "Bad", font.clone(), palette.selection_fg, palette.negative);
        }
        let (caption, color) = match look.number {
            Some(n) => (n.to_string(), if look.selected { visuals.selection.stroke.color } else { visuals.text_color() }),
            None => ("Removed".to_owned(), palette.negative),
        };
        painter.text(pos2(rect.center().x, rect.bottom() - 2.0), Align2::CENTER_BOTTOM, caption, font, color);
        response
    }

    /// Shows page `name` as large as fits `width` and `height`, with its
    /// file name and `status` (a colour and a line of text) below. The same
    /// height is taken whatever the status, so nothing moves.
    pub fn preview(&mut self, ui: &mut egui::Ui, name: Option<&str>, width: f32, height: f32, status: Option<(Color32, &str)>) {
        let Some(name) = name else {
            ui.add_space(height / 2.0 - 10.0);
            ui.vertical_centered(|ui| ui.weak("Click a page to see it here"));
            return;
        };
        self.request_preview(name, ui.ctx());
        // Room for the caption below: a gap, the file name and the status,
        // each after the usual spacing.
        let spacing = ui.spacing().item_spacing.y;
        let caption_height =
            4.0 + ui.text_style_height(&TextStyle::Small) + ui.text_style_height(&TextStyle::Body) + 3.0 * spacing;
        let area = vec2(width, height - caption_height);
        match self.previews.get(name) {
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
        // One line, however long the name: a wrapped name would push the
        // window taller.
        ui.add(egui::Label::new(RichText::new(name).small()).truncate());
        if let Some((color, text)) = status {
            ui.colored_label(color, text);
        }
    }

    /// Decodes a page at preview size in the background, unless it's
    /// already shown or loading. Only a few previews are kept.
    fn request_preview(&mut self, name: &str, ctx: &egui::Context) {
        if self.previews.contains_key(name) || !self.previews_loading.insert(name.to_owned()) {
            return;
        }
        if self.previews.len() >= PREVIEWS_KEPT {
            self.previews.clear();
        }
        let (path, name, tx, ctx) = (self.path.clone(), name.to_owned(), self.preview_requests.clone(), ctx.clone());
        std::thread::spawn(move || {
            let image = run_worker(|| Ok(decode(&CbzReader::open(&path)?.read(&name)?, PREVIEW_MAX)));
            let _ = tx.send((name, image.unwrap_or_default()));
            ctx.request_repaint();
        });
    }
}

/// How a tile is drawn.
#[derive(Default)]
pub struct TileLook<'a> {
    pub selected: bool,
    pub removed: bool,
    pub cover: bool,
    /// Where the bad page it looks like was marked, if it looks like one.
    pub bad: Option<&'a str>,
    /// Its number once removed pages are left out; `None` if it's removed.
    pub number: Option<usize>,
}

/// The pages picked, by name, and the one last clicked: shown in the
/// preview, and where Shift+click picks from.
#[derive(Default)]
pub struct PagePicks {
    pub selected: HashSet<String>,
    pub focus: Option<String>,
}

impl PagePicks {
    /// Picks page `i` of `names` as a click with `modifiers` does.
    pub fn click(&mut self, names: &[&str], i: usize, modifiers: egui::Modifiers) {
        let name = names[i].to_owned();
        let anchor = self.focus.as_ref().and_then(|f| names.iter().position(|n| n == f));
        match anchor {
            Some(anchor) if modifiers.shift => {
                let (from, to) = (anchor.min(i), anchor.max(i));
                if !modifiers.command {
                    self.selected.clear();
                }
                self.selected.extend(names[from..=to].iter().map(|n| (*n).to_owned()));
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

    pub fn contains(&self, name: &str) -> bool {
        self.selected.contains(name)
    }

    /// Picks page `name` as the one pointed at when a key is pressed, unless
    /// it's one of those picked already: then the key is for all of them.
    pub fn point_at(&mut self, name: &str) {
        if !self.contains(name) {
            self.selected = HashSet::from([name.to_owned()]);
            self.focus = Some(name.to_owned());
        }
    }
}

/// Whether Space or R was pressed, to remove or keep the page pointed at, or
/// the selected ones if none is. Not while it's held down, which would keep
/// switching between the two, or when it's meant for something else.
pub fn remove_key_pressed(ui: &egui::Ui) -> bool {
    if ui.ctx().egui_wants_keyboard_input() || !ui.ctx().memory(|m| m.allows_interaction(ui.layer_id())) {
        return false;
    }
    ui.input(|i| {
        i.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key { key: egui::Key::Space | egui::Key::R, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.is_none()
            )
        })
    })
}

/// How many tiles fit across `width`.
pub fn columns(width: f32) -> usize {
    (((width + TILE_GAP) / (TILE.x + TILE_GAP)).floor() as usize).max(1)
}

/// Reads pages of the comic at `path` in the background to add them to the
/// bad page list, sending each to `tx`. `pages` are (name, page number).
pub fn read_bad_pages(path: &Path, pages: Vec<(String, usize)>, tx: Sender<Marked>, ctx: &egui::Context) {
    let (path, ctx) = (path.to_path_buf(), ctx.clone());
    std::thread::spawn(move || {
        let mut reader = CbzReader::open(&path);
        for (name, number) in pages {
            let page = match &mut reader {
                Ok(reader) => run_worker(|| NewBadPage::from_page(&reader.read(&name)?, &path, number)),
                Err(e) => Err(anyhow::anyhow!("{e:#}")),
            };
            let _ = tx.send(page.map_err(|e| format!("{name}: {e:#}")));
            ctx.request_repaint();
        }
    });
}

/// Scales `image` to fit `area`, centred.
pub fn fit(image: Vec2, area: Rect) -> Rect {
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
                let loaded = bytes.and_then(|bytes| {
                    run_worker(|| {
                        let image = image::load_from_memory(&bytes)?;
                        Ok((color_image(&bad_pages::shrink(&image)), Fingerprint::of(&image)))
                    })
                    .ok()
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

    #[test]
    fn picks_pages_like_a_file_list() {
        let names = ["a", "b", "c", "d"];
        let mut picks = PagePicks::default();
        picks.click(&names, 1, egui::Modifiers::NONE);
        picks.click(&names, 3, egui::Modifiers::SHIFT);
        assert_eq!(picks.selected, HashSet::from(["b".to_owned(), "c".to_owned(), "d".to_owned()]));
        picks.click(&names, 2, egui::Modifiers::COMMAND);
        assert!(!picks.contains("c"));
        assert_eq!(picks.focus.as_deref(), Some("c"));
        picks.click(&names, 0, egui::Modifiers::NONE);
        assert_eq!(picks.selected, HashSet::from(["a".to_owned()]));
    }
}
