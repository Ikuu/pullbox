//! The "Edit Info" dialog, for one comic or many at once.
//!
//! When several comics are edited together, fields whose values differ are
//! shown blank as "(multiple values)" and only fields the user actually
//! changes are written back.

use std::path::PathBuf;

use egui::{Color32, RichText, Stroke, StrokeKind, vec2};

use super::widgets;
use crate::comicinfo::ComicInfo;
use crate::comicinfo::fields::{self, FIELDS, FieldDef, FieldKind};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Details,
    Plot,
    Other,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Details, Tab::Plot, Tab::Other];

    fn title(self) -> &'static str {
        match self {
            Tab::Details => "Details",
            Tab::Plot => "Plot & Notes",
            Tab::Other => "Characters & More",
        }
    }

    /// Rows of field names; fields in a row share its width.
    fn layout(self) -> &'static [&'static [&'static str]] {
        match self {
            Tab::Details => &[
                &["Series", "Number", "Count"],
                &["Title", "LocalizedSeries"],
                &["Volume", "Year", "Month", "Day"],
                &["AlternateSeries", "AlternateNumber", "AlternateCount"],
                &["StoryArc", "StoryArcNumber", "SeriesGroup"],
                &["Writer", "Penciller"],
                &["Inker", "Colorist"],
                &["Letterer", "CoverArtist"],
                &["Editor", "Translator"],
                &["Publisher", "Imprint"],
                &["Genre", "Format"],
                &["AgeRating", "LanguageISO", "Manga", "BlackAndWhite"],
                &["Tags"],
            ],
            Tab::Plot => &[&["Summary"], &["Notes"], &["Review"]],
            Tab::Other => &[
                &["Characters"],
                &["Teams"],
                &["MainCharacterOrTeam"],
                &["Locations"],
                &["Web"],
                &["GTIN", "CommunityRating"],
                &["ScanInformation"],
            ],
        }
    }
}

pub enum EditorOutcome {
    Save {
        targets: Vec<PathBuf>,
        /// `(element name, new value)`; an empty value clears the field.
        changes: Vec<(&'static str, String)>,
    },
    /// Look the comics up on ComicVine or AniList; the editor stays open underneath.
    LookUp,
    Cancel,
}

struct FieldState {
    def: &'static FieldDef,
    value: String,
    initial: String,
    /// The comics being edited disagree on this field.
    mixed: bool,
}

impl FieldState {
    fn is_changed(&self) -> bool {
        self.value.trim() != self.initial
    }

    fn is_valid(&self) -> bool {
        self.def.kind.is_valid(self.value.trim())
    }
}

pub struct InfoEditor {
    targets: Vec<PathBuf>,
    /// Why the comics can't be saved, if they can't.
    read_only_reason: Option<String>,
    fields: Vec<FieldState>,
    tab: Tab,
    /// Where the comics are looked up: "ComicVine" or "AniList".
    lookup_source: &'static str,
}

const DIALOG_WIDTH: f32 = 760.0;

impl InfoEditor {
    pub fn new(
        targets: Vec<PathBuf>,
        infos: &[ComicInfo],
        read_only_reason: Option<String>,
        lookup_source: &'static str,
    ) -> Self {
        let fields = FIELDS
            .iter()
            .map(|def| {
                let mut values = infos.iter().map(|info| info.get(def.name).unwrap_or_default());
                let first = values.next().unwrap_or_default();
                let mixed = values.any(|v| v != first);
                let initial = if mixed { String::new() } else { first.to_owned() };
                FieldState { def, value: initial.clone(), initial, mixed }
            })
            .collect();

        Self { targets, read_only_reason, fields, tab: Tab::Details, lookup_source }
    }

    pub fn targets(&self) -> &[PathBuf] {
        &self.targets
    }

    /// The field's current (possibly edited) value.
    pub fn value(&self, name: &str) -> &str {
        fields::order_of(name).map_or("", |i| self.fields[i].value.trim())
    }

    /// Puts `values` into the form as unsaved changes.
    pub fn fill(&mut self, values: &[(&str, String)]) {
        for (name, value) in values {
            if let Some(i) = fields::order_of(name) {
                self.fields[i].value = value.clone();
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<EditorOutcome> {
        // Escape closes an open dropdown first, not the editor with it.
        let dropdown_open = egui::Popup::is_any_open(ctx);
        let modal = egui::Modal::new(egui::Id::new("info_editor")).show(ctx, |ui| {
            ui.set_width(DIALOG_WIDTH);
            self.header(ui);
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height(ctx.content_rect().height() * 0.7)
                .show(ui, |ui| self.tab_contents(ui));
            ui.separator();
            self.footer(ui)
        });

        // Deliberately not closing on backdrop clicks, so a stray click can't lose edits.
        if !dropdown_open && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return Some(EditorOutcome::Cancel);
        }
        modal.inner
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Edit Info");
            ui.label(RichText::new(self.subject()).weak());
        });
        ui.add_space(4.0);
        self.tabs(ui);
    }

    /// The tabs the fields are grouped into, to pick one.
    pub fn tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for tab in Tab::ALL {
                widgets::selectable_value(ui, &mut self.tab, tab, tab.title());
            }
        });
    }

    /// The current tab's fields, scrolling within `height`. For Tidy Up,
    /// which shows the form for one comic at a time.
    pub fn form(&mut self, ui: &mut egui::Ui, height: f32) {
        egui::ScrollArea::vertical().id_salt("info_form").max_height(height).auto_shrink([false, true]).show(ui, |ui| {
            // Room for the scroll bar, so it doesn't cover the fields.
            ui.set_width(ui.available_width() - 12.0);
            self.tab_contents(ui);
        });
    }

    /// How many fields have been changed.
    pub fn changed_count(&self) -> usize {
        self.fields.iter().filter(|f| f.is_changed()).count()
    }

    /// Every field holds a value it can have.
    pub fn is_valid(&self) -> bool {
        self.fields.iter().all(FieldState::is_valid)
    }

    fn subject(&self) -> String {
        match self.targets.as_slice() {
            [single] => single.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            many => format!("{} comics", many.len()),
        }
    }

    fn tab_contents(&mut self, ui: &mut egui::Ui) {
        for row in self.tab.layout() {
            let indices: Vec<usize> = row.iter().filter_map(|name| fields::order_of(name)).collect();
            field_row(ui, &mut self.fields, &indices);
            ui.add_space(6.0);
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) -> Option<EditorOutcome> {
        let changed = self.fields.iter().filter(|f| f.is_changed()).count();
        let all_valid = self.fields.iter().all(FieldState::is_valid);

        let mut outcome = None;
        ui.horizontal(|ui| {
            if let Some(reason) = &self.read_only_reason {
                ui.label(RichText::new(reason).color(ui.visuals().warn_fg_color));
            } else if !all_valid {
                ui.label(RichText::new("Some fields have invalid values").color(ui.visuals().error_fg_color));
            } else if changed > 0 {
                ui.label(format!("{changed} field(s) changed"));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_save = changed > 0 && all_valid && self.read_only_reason.is_none();
                if ui.add_enabled(can_save, egui::Button::new("Save")).clicked() {
                    outcome = Some(EditorOutcome::Save {
                        targets: self.targets.clone(),
                        changes: self.changes(),
                    });
                }
                if ui.button("Cancel").clicked() {
                    outcome = Some(EditorOutcome::Cancel);
                }
                let source = self.lookup_source;
                let lookup = ui
                    .add_enabled(self.read_only_reason.is_none(), egui::Button::new(format!("Look Up on {source}…")))
                    .on_hover_text(if self.targets.len() == 1 {
                        format!("Fill the form from {source}, then review and save")
                    } else {
                        format!("Match each comic on {source} and save directly (unsaved edits here are discarded)")
                    });
                if lookup.clicked() {
                    outcome = Some(EditorOutcome::LookUp);
                }
            });
        });
        outcome
    }

    /// The fields changed, with their new values; an empty value clears one.
    pub fn changes(&self) -> Vec<(&'static str, String)> {
        self.fields
            .iter()
            .filter(|f| f.is_changed())
            .map(|f| (f.def.name, f.value.trim().to_owned()))
            .collect()
    }
}

/// Lays out the given fields side by side, sized by how much text they hold.
fn field_row(ui: &mut egui::Ui, fields: &mut [FieldState], indices: &[usize]) {
    let weight = |kind: FieldKind| match kind {
        FieldKind::Integer | FieldKind::Decimal => 1.0,
        FieldKind::Choice(_) => 2.0,
        FieldKind::Text | FieldKind::Suggest(_) | FieldKind::MultiLine => 4.0,
    };
    let total_weight: f32 = indices.iter().map(|&i| weight(fields[i].def.kind)).sum();
    let spacing = ui.spacing().item_spacing.x;
    let usable = ui.available_width() - spacing * (indices.len() as f32 - 1.0);

    ui.horizontal_top(|ui| {
        for &i in indices {
            let width = usable * weight(fields[i].def.kind) / total_weight;
            ui.vertical(|ui| {
                ui.set_width(width);
                field_editor(ui, &mut fields[i], width);
            });
        }
    });
}

fn field_editor(ui: &mut egui::Ui, field: &mut FieldState, width: f32) {
    let mut label = RichText::new(field.def.label).small();
    if field.is_changed() {
        label = label.color(ui.visuals().warn_fg_color).strong();
    }
    ui.label(label);

    let hint = if field.mixed { "(multiple values)" } else { "" };
    let response = match field.def.kind {
        FieldKind::Choice(options) => choice_editor(ui, field, options, hint, width),
        FieldKind::Suggest(options) => suggest_editor(ui, field, options, hint, width),
        FieldKind::MultiLine => ui.add(
            egui::TextEdit::multiline(&mut field.value)
                .hint_text(hint)
                .desired_width(width)
                .desired_rows(9),
        ),
        _ => ui.add(
            egui::TextEdit::singleline(&mut field.value)
                .hint_text(hint)
                .desired_width(width),
        ),
    };

    if !field.is_valid() {
        let stroke = Stroke::new(1.5, Color32::from_rgb(220, 70, 70));
        ui.painter().rect_stroke(response.rect, 2.0, stroke, StrokeKind::Outside);
        response.on_hover_text("Must be a number");
    }
}

/// A text box with an arrow beside it that lists common values.
fn suggest_editor(
    ui: &mut egui::Ui,
    field: &mut FieldState,
    options: &[&str],
    hint: &str,
    width: f32,
) -> egui::Response {
    const GAP: f32 = 2.0;
    // Only Format has suggestions.
    const HELP: &str = "What sort of comic it is: pick one or type your own. \
                        An Annual's or Omnibus's number isn't counted as an issue of its series.";
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        let arrow_width = ui.spacing().interact_size.y;
        let text = egui::TextEdit::singleline(&mut field.value).hint_text(hint).desired_width(width - arrow_width - GAP);
        let text = ui.add(text).on_hover_text(HELP);

        let size = vec2(arrow_width, text.rect.height());
        let arrow = ui.add(egui::Button::new("").min_size(size)).on_hover_text(HELP);
        let (c, stroke) = (arrow.rect.center(), ui.style().interact(&arrow).fg_stroke);
        let triangle = vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 3.0)];
        ui.painter().add(egui::Shape::convex_polygon(triangle, stroke.color, Stroke::NONE));
        egui::Popup::menu(&arrow).show(|ui| {
            for option in options {
                widgets::selectable_value(ui, &mut field.value, (*option).to_owned(), *option);
            }
        });
        text
    })
    .inner
}

fn choice_editor(
    ui: &mut egui::Ui,
    field: &mut FieldState,
    options: &[&str],
    hint: &str,
    width: f32,
) -> egui::Response {
    let selected = match field.value.as_str() {
        "" if !hint.is_empty() => hint,
        "" => "—",
        value => value,
    };
    egui::ComboBox::from_id_salt(field.def.name)
        .width(width)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            widgets::selectable_value(ui, &mut field.value, String::new(), "—");
            for option in options {
                widgets::selectable_value(ui, &mut field.value, (*option).to_owned(), *option);
            }
        })
        .response
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Pos2, Rect, Shape};

    /// Draws the editor once; returns the texts shown and the arrows painted, and where.
    fn draw(e: &mut InfoEditor, ctx: &egui::Context, events: Vec<Event>) -> (bool, Vec<(String, Rect)>, Vec<Rect>) {
        let mut cancelled = false;
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 1600.0))), events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            cancelled = matches!(e.show(ui.ctx()), Some(EditorOutcome::Cancel));
        });
        output.textures_delta.clear();
        let (mut texts, mut arrows) = (Vec::new(), Vec::new());
        for clipped in &output.shapes {
            match &clipped.shape {
                Shape::Text(text) => texts.push((text.galley.text().to_owned(), text.visual_bounding_rect())),
                Shape::Path(path) if path.points.len() == 3 && path.closed => arrows.push(path.visual_bounding_rect()),
                _ => {}
            }
        }
        (cancelled, texts, arrows)
    }

    fn click(e: &mut InfoEditor, ctx: &egui::Context, pos: Pos2) {
        let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        draw(e, ctx, vec![Event::PointerMoved(pos)]);
        draw(e, ctx, vec![button(true)]);
        draw(e, ctx, vec![button(false)]);
        draw(e, ctx, Vec::new());
    }

    #[test]
    fn a_format_can_be_picked_or_typed() {
        let ctx = egui::Context::default();
        crate::theme::apply_for_test(&ctx);
        let mut info = ComicInfo::default();
        info.set("Format", "Director's Cut");
        let mut e = InfoEditor::new(vec!["a.cbz".into()], &[info], None, "ComicVine");
        // The editor takes about ten frames to grow to its full height.
        for _ in 0..20 {
            draw(&mut e, &ctx, Vec::new());
        }
        assert!(e.is_valid() && e.changed_count() == 0, "not a suggestion, but kept");
        let (_, texts, arrows) = draw(&mut e, &ctx, Vec::new());
        let label = texts.iter().find(|(t, _)| t == "Format").expect("the field is shown").1;
        // Beside the text box, just below its label; the other dropdowns are further down.
        let arrow = *arrows.iter().find(|a| (0.0..40.0).contains(&(a.top() - label.bottom()))).expect("it has an arrow");
        let dialog = ctx.memory(|m| m.area_rect(egui::Id::new("info_editor"))).unwrap();
        assert!(dialog.contains_rect(arrow), "{arrow:?} in {dialog:?}");

        // Escape only closes the list.
        click(&mut e, &ctx, arrow.center());
        let escape = Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        assert!(!draw(&mut e, &ctx, vec![escape]).0);
        let (_, texts, _) = draw(&mut e, &ctx, Vec::new());
        assert!(!texts.iter().any(|(t, _)| t == "Annual"));

        click(&mut e, &ctx, arrow.center());
        let (_, texts, _) = draw(&mut e, &ctx, Vec::new());
        let annual = texts.iter().find(|(t, _)| t == "Annual").expect("the list is open").1;
        click(&mut e, &ctx, annual.center());
        assert_eq!(e.changes(), [("Format", "Annual".to_owned())]);
    }
}
