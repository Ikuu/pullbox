//! Fill Empty Fields from Metron: looks the comics up on Metron in the
//! background and shows what would change in each (age rating, imprint,
//! genre, format, barcode, issue count), to accept or not before anything
//! is written. Empty fields are ticked; fields that already have another
//! value are shown unticked, so they're kept unless the user ticks them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Result, bail};
use egui::RichText;

use super::FieldValues;
use crate::archive;
use crate::comicinfo::{ComicInfo, fields};
use crate::library::metron_check::{self, Found};
use crate::metron;
use crate::providers::http::stops_lookups;
use crate::theme;
use crate::util::run_worker;

/// Seconds Metron takes per comic: about three requests, 20 allowed a minute.
const SECS_PER_COMIC: usize = 9;

/// A field Metron has a value for that differs from the comic's.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub field: &'static str,
    /// Empty if the comic has none.
    pub current: String,
    pub new: String,
    pub apply: bool,
}

/// What would change in a comic: Metron's values that differ from its own.
/// Those filling an empty field are ticked.
pub fn changes(info: &ComicInfo, values: Vec<(&'static str, String)>) -> Vec<Change> {
    values
        .into_iter()
        .filter_map(|(field, new)| {
            let current = info.get(field).unwrap_or_default().to_owned();
            let empty = current.is_empty() || current == "Unknown";
            (current != new).then_some(Change { field, apply: empty, current: if empty { String::new() } else { current }, new })
        })
        .collect()
}

/// A field's name as the window shows it.
fn field_label(field: &str) -> &str {
    match field {
        "GTIN" => "Barcode",
        "Count" => "Issue Count",
        _ => fields::order_of(field).map_or(field, |i| fields::FIELDS[i].label),
    }
}

pub enum MetronFillOutcome {
    /// The ticked changes, per comic.
    Apply(Vec<(PathBuf, FieldValues)>),
    /// Tidy Up: go on to the next step without applying anything.
    Skip,
    Cancel,
}

enum State {
    Waiting,
    Found(Vec<Change>),
    Failed(String),
}

struct Item {
    path: PathBuf,
    name: String,
    state: State,
}

enum Event {
    /// Looking up the comic at this index.
    Current(usize),
    Looked { index: usize, result: Result<Vec<Change>, String> },
    /// Metron can't be used for now: the rest weren't looked up.
    Stopped(String),
    Finished,
}

pub struct MetronFillDialog {
    items: Vec<Item>,
    events: Receiver<Event>,
    stop: Arc<AtomicBool>,
    current: Option<usize>,
    running: bool,
    /// Why the lookup stopped early, if it did.
    stopped: Option<String>,
    /// A step of Tidy Up, which can be skipped.
    tidy: bool,
}

impl Drop for MetronFillDialog {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl MetronFillDialog {
    pub fn new(paths: Vec<PathBuf>, (user, password): (String, String), ctx: &egui::Context) -> Self {
        let items = paths
            .iter()
            .map(|path| Item {
                path: path.clone(),
                name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                state: State::Waiting,
            })
            .collect();
        let (tx, events) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let send = |event| {
                let _ = tx.send(event);
                ctx.request_repaint();
            };
            let client = metron::Client::new(&user, &password);
            // Many comics are often in the same series.
            let mut series = HashMap::new();
            for (index, path) in paths.iter().enumerate() {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                send(Event::Current(index));
                match run_worker(|| look_up(&client, &mut series, path)) {
                    Ok(changes) => send(Event::Looked { index, result: Ok(changes) }),
                    Err(e) if stops_lookups(&e) => {
                        send(Event::Stopped(format!("{e:#}")));
                        return;
                    }
                    Err(e) => send(Event::Looked { index, result: Err(format!("{e:#}")) }),
                }
            }
            send(Event::Finished);
        });
        Self { items, events, stop, current: None, running: true, stopped: None, tidy: false }
    }

    /// Makes it a step of Tidy Up: it can be skipped, and Cancel stops tidying.
    pub fn in_tidy_up(mut self) -> Self {
        self.tidy = true;
        self
    }

    fn receive_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Current(index) => self.current = Some(index),
                Event::Looked { index, result } => {
                    self.items[index].state = match result {
                        Ok(changes) => State::Found(changes),
                        Err(error) => State::Failed(error),
                    };
                }
                Event::Stopped(error) => {
                    self.stopped = Some(error);
                    self.finish();
                }
                Event::Finished => self.finish(),
            }
        }
    }

    fn finish(&mut self) {
        self.running = false;
        self.current = None;
    }

    fn looked_up(&self) -> usize {
        self.items.iter().filter(|i| !matches!(i.state, State::Waiting)).count()
    }

    /// (changes ticked, comics they're in).
    fn ticked(&self) -> (usize, usize) {
        let per_comic = self.items.iter().map(|item| match &item.state {
            State::Found(changes) => changes.iter().filter(|c| c.apply).count(),
            _ => 0,
        });
        per_comic.fold((0, 0), |(changes, comics), n| (changes + n, comics + usize::from(n > 0)))
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<MetronFillOutcome> {
        let width = (ctx.content_rect().width() - 60.0).clamp(480.0, 760.0);
        let body_height = (ctx.content_rect().height() - 220.0).clamp(160.0, 560.0);
        let modal = egui::Modal::new(egui::Id::new("metron_fill_dialog")).show(ctx, |ui| {
            ui.set_width(width);
            self.layout(ui, body_height, false)
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return Some(MetronFillOutcome::Cancel);
        }
        modal.inner
    }

    /// The dialog's contents, filling `size` of Tidy Up's window.
    pub fn contents(&mut self, ui: &mut egui::Ui, size: egui::Vec2) -> Option<MetronFillOutcome> {
        self.layout(ui, size.y, true)
    }

    /// With `fill`, the comics take what's left of `height` once the header
    /// and footer are in, so the footer sits at the bottom; otherwise
    /// `height` is the most the comics take.
    fn layout(&mut self, ui: &mut egui::Ui, height: f32, fill: bool) -> Option<MetronFillOutcome> {
        self.receive_events();
        let top = ui.cursor().top();
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        self.header(ui);
        ui.separator();
        // Room for the footer.
        let body_height = if fill { (height - (ui.cursor().top() - top) - 44.0).max(160.0) } else { height };
        egui::ScrollArea::vertical().max_height(body_height).auto_shrink([false, !fill]).show(ui, |ui| self.body(ui));
        ui.separator();
        self.footer(ui)
    }

    fn header(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Fill Empty Fields from Metron");
            let total = self.items.len();
            if self.running {
                ui.spinner();
                let left = (total - self.looked_up()) * SECS_PER_COMIC;
                let eta = if left >= 90 { format!(", about {} minutes left", left.div_ceil(60)) } else { String::new() };
                ui.weak(format!("Looking up {} of {total}{eta}", (self.looked_up() + 1).min(total)));
            } else {
                ui.weak(format!("Looked up {} of {total}", self.looked_up()));
            }
        });
        ui.weak(
            "Metron has some fields ComicVine doesn't. Nothing is written until you click Apply. \
             Fields that already have a different value are unticked, so they're kept unless you tick them.",
        );
        if let Some(error) = &self.stopped {
            ui.colored_label(theme::palette().negative, format!("Metron: {error}. The rest weren't looked up."));
        }
    }

    fn body(&mut self, ui: &mut egui::Ui) {
        let palette = theme::palette();
        let running = self.running;
        let current = self.current;
        for (index, item) in self.items.iter_mut().enumerate() {
            ui.add_space(4.0);
            ui.label(RichText::new(&item.name).family(theme::bold()));
            ui.indent(index, |ui| match &mut item.state {
                State::Waiting if running && current == Some(index) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak("Looking up…");
                    });
                }
                State::Waiting if running => {
                    ui.weak("Waiting");
                }
                State::Waiting => {
                    ui.weak("Not looked up");
                }
                State::Failed(error) => {
                    ui.colored_label(palette.neutral, capitalise(error));
                }
                State::Found(changes) if changes.is_empty() => {
                    ui.weak("Nothing to change: it already has what Metron has");
                }
                State::Found(changes) => change_grid(ui, index, changes),
            });
        }
    }

    fn footer(&self, ui: &mut egui::Ui) -> Option<MetronFillOutcome> {
        let mut outcome = None;
        ui.horizontal(|ui| {
            if self.running {
                ui.label(RichText::new("Applying now skips the comics not looked up yet.").small().weak());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (changes, comics) = self.ticked();
                let label = match (changes, comics) {
                    (0, _) => "Apply".to_owned(),
                    (1, _) => "Apply 1 Change".to_owned(),
                    (n, 1) => format!("Apply {n} Changes"),
                    (n, c) => format!("Apply {n} Changes to {c} Comics"),
                };
                let label = if self.tidy { format!("{label} and Continue") } else { label };
                if ui.add_enabled(changes > 0, egui::Button::new(label)).clicked() {
                    outcome = Some(MetronFillOutcome::Apply(self.to_apply()));
                }
                if self.tidy && ui.button("Skip").on_hover_text("Go on to the next step without changing these comics").clicked() {
                    outcome = Some(MetronFillOutcome::Skip);
                }
                if ui.button(if self.tidy { "Stop Tidying" } else { "Cancel" }).clicked() {
                    outcome = Some(MetronFillOutcome::Cancel);
                }
            });
        });
        outcome
    }

    fn to_apply(&self) -> Vec<(PathBuf, FieldValues)> {
        self.items
            .iter()
            .filter_map(|item| {
                let State::Found(changes) = &item.state else { return None };
                let values: FieldValues = changes.iter().filter(|c| c.apply).map(|c| (c.field, c.new.clone())).collect();
                (!values.is_empty()).then(|| (item.path.clone(), values))
            })
            .collect()
    }
}

/// A comic's changes: a tick box and field name, what it has, and Metron's value.
fn change_grid(ui: &mut egui::Ui, id: usize, changes: &mut [Change]) {
    // A grid column starts narrow and only grows to fit what's in it, so
    // wrapped labels would stay squeezed (a letter or two a line).
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    egui::Grid::new(("metron_changes", id)).num_columns(3).spacing([16.0, 4.0]).show(ui, |ui| {
        for change in changes.iter_mut() {
            ui.checkbox(&mut change.apply, field_label(change.field));
            if change.current.is_empty() {
                ui.weak("empty");
            } else {
                ui.label(RichText::new(&change.current).strikethrough().weak())
                    .on_hover_text("What it has now: kept unless ticked");
            }
            ui.label(&change.new);
            ui.end_row();
        }
    });
}

fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// What Metron would change in a comic. `series` keeps the series already
/// fetched, for their issue counts.
fn look_up(client: &metron::Client, series: &mut HashMap<u64, metron::Series>, path: &Path) -> Result<Vec<Change>> {
    let info = archive::read_comic_info(path)?;
    let id = match metron_check::find_issue(client, &info)? {
        Found::Issue { id, .. } => id,
        Found::NotOnMetron => bail!("Metron hasn't got this issue"),
        Found::Untagged => bail!("not matched to an issue yet: look it up on ComicVine first"),
    };
    let detail = client.issue(id)?;
    let in_series = match series.entry(detail.series.id) {
        std::collections::hash_map::Entry::Occupied(found) => found.into_mut(),
        std::collections::hash_map::Entry::Vacant(slot) => slot.insert(client.series(detail.series.id)?),
    };
    Ok(changes(&info, metron::comicinfo_values(&detail, Some(in_series))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_only_empty_fields() {
        let mut info = ComicInfo::default();
        info.set("AgeRating", "Unknown");
        info.set("Genre", "Superhero");
        info.set("Format", "TPB");
        let values = vec![
            ("AgeRating", "Mature 17+".to_owned()),
            ("Genre", "Fantasy".to_owned()),
            ("Format", "TPB".to_owned()),
            ("GTIN", "9781607066019".to_owned()),
        ];
        let changes = changes(&info, values);
        let summary: Vec<_> = changes.iter().map(|c| (c.field, c.current.as_str(), c.apply)).collect();
        assert_eq!(
            summary,
            [("AgeRating", "", true), ("Genre", "Superhero", false), ("GTIN", "", true)],
            "\"Unknown\" counts as empty; the same value isn't a change"
        );
        assert_eq!(field_label("GTIN"), "Barcode");
        assert_eq!(field_label("AgeRating"), "Age Rating");
    }

    /// A dialog with one comic looked up, without looking anything up.
    fn looked_up(changes: Vec<Change>) -> MetronFillDialog {
        let (_, events) = channel();
        let item = Item { path: PathBuf::from("/c/a.cbz"), name: "a.cbz".into(), state: State::Found(changes) };
        let stop = Arc::new(AtomicBool::new(false));
        MetronFillDialog { items: vec![item], events, stop, current: None, running: false, stopped: None, tidy: true }
    }

    #[test]
    fn field_names_stay_on_one_line_in_tidy_up() {
        let ctx = egui::Context::default();
        theme::apply_for_test(&ctx);
        let barcode = Change { field: "GTIN", current: String::new(), new: "70985304713100711".into(), apply: true };
        let mut dialog = looked_up(vec![barcode]);
        let mut row_height = 0.0;
        for _ in 0..3 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                // As in Tidy Up's window, which wraps text.
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                let top = ui.cursor().top();
                dialog.body(ui);
                row_height = ui.cursor().top() - top;
            });
            output.textures_delta.clear();
        }
        // The comic's name and one row of changes (about 52 points), not
        // "Bar / co / de" (about 74).
        assert!(row_height < 62.0, "the change takes {row_height} points");
    }
}
