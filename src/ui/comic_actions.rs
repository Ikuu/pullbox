//! Interaction shared by the list and grid views: clicking, the right-click
//! menu and keyboard shortcuts.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::Selection;
use crate::archive::Format;
use crate::icons;
use crate::library::{ComicRecord, LibraryKind, Root, kind_of};

/// The menu item that fills empty fields from Metron, and what it does.
pub const METRON_DETAILS_LABEL: &str = "Fill Empty Fields from Metron…";
pub const METRON_DETAILS_HOVER: &str = "Fill in fields ComicVine doesn't have — age rating, imprint, genre, format, barcode, and the issue count of a finished series — from Metron, where they're empty. Shows what would change before anything is written.\n\nWorks for comics already looked up on ComicVine. Takes a few seconds a comic: Metron allows 20 requests a minute.";

/// The menu item that tidies comics up, and what it does.
pub const TIDY_UP_LABEL: &str = "Tidy Up…";
pub const TIDY_UP_HOVER: &str = "Convert, look up, remove bad pages and compress, one step after another, as chosen in Settings. Look-ups and bad pages are shown to check before anything is written.";

/// Something the user asked to do with comics.
pub enum ComicAction {
    /// Edit the metadata of these comics (in display order).
    EditInfo(Vec<PathBuf>),
    ConvertToCbz(Vec<PathBuf>),
    CompressAvif(Vec<PathBuf>),
    /// Remove, reorder or choose the cover among a comic's pages.
    EditPages(PathBuf),
    /// Look up on ComicVine, or AniList for manga.
    LookUp(Vec<PathBuf>),
    /// Fill in the fields Metron has and ComicVine doesn't.
    AddMetronDetails(Vec<PathBuf>),
    /// Convert, look up, remove bad pages and compress, as set in Settings.
    TidyUp(Vec<PathBuf>),
    /// Take these comics off the To Tidy list without tidying them.
    MarkTidied(Vec<PathBuf>),
    /// Show the comic in its folder, e.g. from Recently Added or a search.
    ShowInLibrary(PathBuf),
    OpenInFileManager(PathBuf),
}

/// The comics a view is showing, and the current selection among them.
pub struct ComicView<'a> {
    pub comics: &'a [ComicRecord],
    /// Indices into `comics`, in display order.
    pub visible: &'a [usize],
    pub selection: &'a mut Selection,
    /// The library folders, which decide where comics are looked up.
    pub roots: &'a [Root],
    /// The folder shown, if the view is a folder with no search applied.
    pub folder: Option<&'a Path>,
    /// Comics on the To Tidy list.
    pub to_tidy: &'a HashSet<PathBuf>,
}

impl ComicView<'_> {
    fn selected(&self) -> Vec<PathBuf> {
        self.selection.paths_in_order(self.comics, self.visible)
    }

    /// Handles Ctrl+A (select all) and Ctrl+I (edit info).
    pub fn keyboard_shortcuts(&mut self, ui: &egui::Ui) -> Option<ComicAction> {
        if ui.ctx().egui_wants_keyboard_input() {
            return None;
        }
        let (select_all, edit) = ui.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::A),
                i.modifiers.command && i.key_pressed(egui::Key::I),
            )
        });
        if select_all {
            self.selection.select_all(self.comics, self.visible);
        }
        (edit && !self.selection.is_empty()).then(|| ComicAction::EditInfo(self.selected()))
    }

    /// Handles clicks and the context menu on the item at `position`.
    pub fn item_interaction(&mut self, response: &egui::Response, position: usize) -> Option<ComicAction> {
        let comic = &self.comics[self.visible[position]];
        let mut action = None;

        if response.clicked() {
            let modifiers = response.ctx.input(|i| i.modifiers);
            self.selection.click(modifiers, position, self.comics, self.visible);
        }
        if response.double_clicked() {
            self.selection.select_only(position, &comic.path);
            action = Some(ComicAction::EditInfo(vec![comic.path.clone()]));
        }
        if response.secondary_clicked() && !self.selection.contains(&comic.path) {
            self.selection.select_only(position, &comic.path);
        }

        response.context_menu(|ui| {
            action = self.context_menu(ui, comic);
            if action.is_some() {
                ui.close();
            }
        });
        action
    }

    fn context_menu(&self, ui: &mut egui::Ui, comic: &ComicRecord) -> Option<ComicAction> {
        let count = self.selection.len();
        let edit_label = if count > 1 { format!("Edit Info ({count} comics)…") } else { "Edit Info…".to_owned() };

        if ui.add(icons::button("document-edit", "", &edit_label).shortcut_text("Ctrl+I")).clicked() {
            return Some(ComicAction::EditInfo(self.selected()));
        }
        let kind = kind_of(self.roots, &comic.path);
        if ui.add(icons::button("globe", "", &format!("Look Up on {}…", kind.lookup_source()))).clicked() {
            return Some(ComicAction::LookUp(self.selected()));
        }
        if kind == LibraryKind::Comic
            && ui
                .add(icons::button("tag-new", "", METRON_DETAILS_LABEL))
                .on_hover_text(METRON_DETAILS_HOVER)
                .clicked()
        {
            return Some(ComicAction::AddMetronDetails(self.selected()));
        }
        let one = count == 1;
        let cbz = comic.format == Format::Cbz;
        let pages = ui
            .add_enabled(one && cbz, icons::button("document-multiple", "", "Edit Pages…"))
            .on_disabled_hover_text(if one { "CBR files are read-only — convert them to CBZ first" } else { "Select one comic" });
        if pages.clicked() {
            return Some(ComicAction::EditPages(comic.path.clone()));
        }
        ui.separator();
        if ui.add(icons::button("edit-clear-all", "", TIDY_UP_LABEL)).on_hover_text(TIDY_UP_HOVER).clicked() {
            return Some(ComicAction::TidyUp(self.selected()));
        }
        let selected = self.selected();
        if selected.iter().any(|p| self.to_tidy.contains(p))
            && ui.add(icons::button("checkmark", "", "Mark as Tidied")).on_hover_text("Take it off To Tidy as it is").clicked()
        {
            return Some(ComicAction::MarkTidied(selected));
        }
        if ui.add(icons::button("convert", "", "Convert to CBZ")).clicked() {
            return Some(ComicAction::ConvertToCbz(self.selected()));
        }
        if ui.add(icons::button("archive-insert", "", "Compress to AVIF…")).clicked() {
            return Some(ComicAction::CompressAvif(self.selected()));
        }
        ui.separator();
        // Nothing to do if the comic's folder is already what's shown.
        if self.folder != Some(comic.folder()) && ui.add(icons::button("go-jump", "", "Show in Library")).clicked() {
            return Some(ComicAction::ShowInLibrary(comic.path.clone()));
        }
        if ui.add(icons::button("folder-open", "", "Show in File Manager")).clicked() {
            return Some(ComicAction::OpenInFileManager(comic.folder().to_path_buf()));
        }
        None
    }
}
