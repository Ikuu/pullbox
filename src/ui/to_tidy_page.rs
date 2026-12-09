//! The To Tidy page: the comics that have turned up and haven't been tidied
//! up, as covers, with Tidy Up at the top. It takes the place of the toolbar,
//! comic view and details pane, like the pull list.

use crate::tidy::count;

/// What's on To Tidy, for the summary under the heading.
#[derive(Clone, Copy, Default)]
pub struct ToTidyCounts {
    pub comics: usize,
    pub to_convert: usize,
    pub uncompressed: usize,
    pub selected: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ToTidyAction {
    TidyAll,
    TidySelected,
    MarkSelectedTidied,
}

/// Draws the heading, summary and buttons. `busy` is why nothing can be
/// tidied right now, if it can't.
pub fn header(ui: &mut egui::Ui, counts: ToTidyCounts, busy: Option<&str>, cover_width: &mut f32) -> Option<ToTidyAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.heading("To Tidy");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if counts.comics == 0 {
                return;
            }
            let all = ui
                .add_enabled(busy.is_none(), egui::Button::new("Tidy Up All…"))
                .on_hover_text(super::comic_actions::TIDY_UP_HOVER)
                .on_disabled_hover_text(busy.unwrap_or_default());
            if all.clicked() {
                action = Some(ToTidyAction::TidyAll);
            }
            let selected_reason = busy.or((counts.selected == 0).then_some("Select comics first"));
            let selected = ui
                .add_enabled(selected_reason.is_none(), egui::Button::new("Tidy Up Selected…"))
                .on_hover_text("Tidy up just the selected comics")
                .on_disabled_hover_text(selected_reason.unwrap_or_default());
            if selected.clicked() {
                action = Some(ToTidyAction::TidySelected);
            }
            let marked = ui
                .add_enabled(counts.selected > 0, egui::Button::new("Mark as Tidied"))
                .on_hover_text("Take the selected comics off To Tidy without changing them")
                .on_disabled_hover_text("Select comics first");
            if marked.clicked() {
                action = Some(ToTidyAction::MarkSelectedTidied);
            }
            ui.add_space(8.0);
            ui.add(egui::Slider::new(cover_width, super::comic_grid::MIN_CELL_WIDTH..=super::comic_grid::MAX_CELL_WIDTH).show_value(false))
                .on_hover_text("Cover size");
        });
    });
    if counts.comics > 0 {
        ui.weak(summary(counts));
    }
    ui.add_space(2.0);
    ui.separator();
    action
}

/// Shown in place of the covers when there's nothing to tidy.
pub fn empty_hint(ui: &mut egui::Ui) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() / 3.0);
        ui.heading("All tidy");
        ui.add_space(4.0);
        ui.weak("Comics that turn up in the library are put here until they're tidied up.");
    });
}

/// "12 comics haven't been tidied up: 3 to convert to CBZ, 9 to compress.
/// 2 selected."
pub fn summary(counts: ToTidyCounts) -> String {
    let mut text = format!(
        "{} {} been tidied up",
        count(counts.comics),
        if counts.comics == 1 { "hasn't" } else { "haven't" }
    );
    let mut parts = Vec::new();
    if counts.to_convert > 0 {
        parts.push(format!("{} to convert to CBZ", counts.to_convert));
    }
    if counts.uncompressed > 0 {
        parts.push(format!("{} to compress", counts.uncompressed));
    }
    if parts.is_empty() {
        text += ".";
    } else {
        text += &format!(": {}.", parts.join(", "));
    }
    if counts.selected > 0 {
        text += &format!(" {} selected.", counts.selected);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_says_what_needs_doing() {
        let counts = ToTidyCounts { comics: 12, to_convert: 3, uncompressed: 9, selected: 0 };
        assert_eq!(summary(counts), "12 comics haven't been tidied up: 3 to convert to CBZ, 9 to compress.");
        let counts = ToTidyCounts { comics: 1, to_convert: 0, uncompressed: 0, selected: 1 };
        assert_eq!(summary(counts), "1 comic hasn't been tidied up. 1 selected.");
    }
}
