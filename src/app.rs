//! Top-level application state and window layout.

mod operations;
mod editing;
mod tidy_up;
mod tracking;
mod dialogs;
mod library;
mod modals;
mod reading;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;

use modals::Modal;
use reading::{InfoReading, ReadFor};

use crate::anilist::MangaLookup;
use crate::archive::{self, Format};
use crate::bad_pages::{self, NewBadPage};
use crate::comicvine::Lookup;
use crate::convert::{self, CompressOptions, Rewrite};
use crate::jobs::{self, JobEvent, JobHandle, JobKind, JobReport};
use crate::library::scanner::{self, ScanEvent, ScanHandle, ScanReport};
use crate::library::series_check::{self, MetronFacts};
use crate::library::watch::LibraryWatch;
use crate::library::{ComicRecord, Database, LibraryKind, Root, kind_of, pull_list, stats};
use crate::ui::{
    ALREADY_COMPRESSED, AboutDialog, AddFolderDialog, AddFolderOutcome, AniListDialog, AniListTarget, BadPagesDialog, BadPagesOutcome, Check, Removed, ComicAction, ComicGrid, ComicTable, ComicVineDialog, ComicVineTarget, ComicView, CompressDialog, CompressOutcome,
    DetailsPane, EditorOutcome, ErrorsDialog, FieldValues, FolderTree, HealthDialog, HealthOutcome, InfoEditor, PageEditor,
    LookupDialog, MetronAccess, MetronFillDialog, MetronFillOutcome, PageEditorOutcome, PullListOutcome, PullListView, QuitOutcome, Scope, ScrapeOutcome,
    ArcsOutcome, Selection, SeriesCheckDialog, SeriesCheckOutcome, SettingsDialog, SettingsOutcome, StatsDialog,
    StoryArcsDialog, DetailsItem, DetailsOutcome, DetailsReview, JobStatus, TidyAction, TidyView, TidyWindow, ToastKind, Toasts,
    TreeAction, comic_grid, comic_progress, job_fraction, progress_bar,
    show_quit_dialog, widgets,
};
use crate::icons::{self, Tone};
use crate::ui::comic_actions::{METRON_DETAILS_HOVER, METRON_DETAILS_LABEL, TIDY_UP_HOVER, TIDY_UP_LABEL};
use crate::ui::to_tidy_page::{self, ToTidyAction, ToTidyCounts};
use crate::settings::{Settings, ViewMode};
use crate::theme;
use crate::thumbnails::Thumbnails;
use crate::tidy::{Needs, Step, TidyRun};
use crate::util::{format_bytes, now_secs, open_in_file_manager, today};

/// Width of the details pane, including its margins.
const DETAILS_WIDTH: f32 = 320.0;
/// What the ComicInfo `Manga` field is set to for comics in manga folders.
const MANGA_DEFAULT: &str = "YesAndRightToLeft";

pub struct PullboxApp {
    db_path: PathBuf,
    db: Database,
    roots: Vec<Root>,
    comics: Vec<ComicRecord>,
    /// Comics on the To Tidy list.
    to_tidy: HashSet<PathBuf>,

    tree: FolderTree,
    /// Text in the box above the folder tree.
    tree_filter: String,
    table: ComicTable,
    grid: ComicGrid,
    details: DetailsPane,
    view_mode: ViewMode,
    selection: Selection,
    thumbnails: Thumbnails,
    filter: Filter,
    /// Indices into `comics` that pass the filter, in display order.
    visible: Vec<usize>,
    last_search: String,
    /// Comics added at or after this time (seconds since the Unix epoch)
    /// count as recently added.
    recent_since: i64,

    settings: Settings,
    settings_writer: crate::settings::Writer,

    /// Dialogs that take over the window, the one shown last.
    modals: Vec<Modal>,
    /// Comics' details being read, to be edited.
    reading: Option<InfoReading>,
    series_check: Option<SeriesCheckDialog>,
    health: Option<HealthDialog>,
    bad_pages: Option<BadPagesDialog>,
    /// Tidy Up's window, from before it starts until it's closed.
    tidy: Option<TidyWindow>,
    /// Kept once made, so a check carries on while the library is shown.
    pull_list: Option<PullListView>,
    /// The pull list is shown in place of the comics.
    pull_list_open: bool,
    stats: Option<StatsDialog>,
    /// A comic to scroll into view in the list or grid next frame.
    scroll_to: Option<PathBuf>,
    /// A folder to expand the tree to and scroll into view next frame.
    tree_reveal: Option<PathBuf>,
    /// Last used compression settings, offered again next time.
    compress_options: CompressOptions,

    scan: Option<ScanProgress>,
    watch: Option<LibraryWatch>,
    job: Option<JobProgress>,
    status: String,
    toasts: Toasts,
    /// What the last scan or job couldn't process, offered from the status bar.
    errors: Option<ErrorsDialog>,
    /// Problems scans have reported, so automatic ones don't repeat them.
    scan_problems: HashSet<(PathBuf, String)>,
    /// Quit as soon as the (cancelled) job has stopped.
    quit_when_idle: bool,
}

/// What the user has narrowed the comic list down to.
struct Filter {
    scope: Scope,
    include_subfolders: bool,
    search: String,
}

struct ScanProgress {
    handle: ScanHandle,
    label: String,
    automatic: bool,
    /// Not just a folder of it.
    whole_library: bool,
    done: usize,
    total: usize,
}

struct JobProgress {
    handle: JobHandle,
    /// A step of Tidy Up, which goes on once it's done.
    tidy: bool,
    done: usize,
    total: usize,
    current: String,
    /// What's being done to the current comic, and how much of it is done.
    comic: Option<(convert::Stage, f32)>,
}

impl JobProgress {
    fn status(&self) -> JobStatus<'_> {
        JobStatus {
            title: self.handle.kind.title(),
            done: self.done,
            total: self.total,
            current: &self.current,
            comic: self.comic,
            cancelling: self.handle.is_cancelling(),
        }
    }

    /// Removing bad pages for the Bad Pages window, rather than Tidy Up.
    fn is_bad_page_removal(&self) -> bool {
        self.handle.kind == JobKind::RemoveBadPages && !self.tidy
    }
}

impl PullboxApp {
    pub fn new(db_path: PathBuf, ctx: &egui::Context) -> Result<Self> {
        let (settings, problem) = Settings::load();
        let mut app = Self::with_settings(db_path, settings, Thumbnails::default_dir(), ctx)?;
        if let Some(problem) = problem {
            app.notify(ToastKind::Warning, problem);
        }
        Ok(app)
    }

    fn with_settings(db_path: PathBuf, settings: Settings, thumbnail_dir: PathBuf, ctx: &egui::Context) -> Result<Self> {
        let db = Database::open(&db_path)?;
        let mut app = Self {
            db_path,
            db,
            roots: Vec::new(),
            comics: Vec::new(),
            to_tidy: HashSet::new(),
            tree: FolderTree::default(),
            tree_filter: String::new(),
            table: ComicTable::default(),
            grid: ComicGrid::default(),
            details: DetailsPane::default(),
            view_mode: settings.default_view,
            selection: Selection::default(),
            thumbnails: Thumbnails::new(thumbnail_dir, ctx),
            filter: Filter {
                scope: Scope::All,
                include_subfolders: true,
                search: String::new(),
            },
            visible: Vec::new(),
            last_search: String::new(),
            recent_since: 0,
            settings,
            settings_writer: crate::settings::Writer::new(ctx.clone()),
            modals: Vec::new(),
            reading: None,
            series_check: None,
            health: None,
            bad_pages: None,
            tidy: None,
            pull_list: None,
            pull_list_open: false,
            stats: None,
            scroll_to: None,
            tree_reveal: None,
            compress_options: CompressOptions::default(),
            scan: None,
            watch: None,
            job: None,
            status: String::new(),
            toasts: Toasts::default(),
            errors: None,
            scan_problems: HashSet::new(),
            quit_when_idle: false,
        };
        app.table.set_hidden_columns(&app.settings.hidden_columns);
        app.reload()?;
        Ok(app)
    }

    // ----- library management -----

    fn add_folder(&mut self) {
        if self.job_running() { return; }
        if let Some(folder) = rfd::FileDialog::new().set_title("Add Library Folder").pick_folder() {
            self.modals.push(Modal::AddFolder(AddFolderDialog::new(folder)));
        }
    }

    fn show_add_folder_dialog(&mut self, ctx: &egui::Context) {
        let Some(Modal::AddFolder(dialog)) = self.modals.last_mut() else { return };
        match dialog.show(ctx) {
            Some(AddFolderOutcome::Add(folder, kind)) => {
                self.modals.pop();
                self.report_error(self.db.add_root(&folder, kind));
                let reloaded = self.reload();
                self.report_error(reloaded);
                self.start_scan(ctx);
            }
            Some(AddFolderOutcome::Cancel) => {
                self.modals.pop();
            }
            None => {}
        }
    }

    fn set_root_kind(&mut self, root: &Path, kind: LibraryKind) {
        let saved = self.db.add_root(root, kind);
        if saved.is_ok() {
            let name = root.file_name().unwrap_or(root.as_os_str()).to_string_lossy();
            self.notify(ToastKind::Success, format!("“{name}” now holds {}", kind.label().to_lowercase()));
        }
        self.report_error(saved);
        let reloaded = self.reload();
        self.report_error(reloaded);
    }

    /// What the library folder holding `path` holds.
    fn kind_of(&self, path: &Path) -> LibraryKind {
        kind_of(&self.roots, path)
    }

    fn remove_root(&mut self, ctx: &egui::Context, root: &Path) {
        if self.job_running() { return; }
        self.report_error(self.db.remove_root(root));
        if self.filter.scope.folder().is_some_and(|f| f.starts_with(root)) {
            self.filter.scope = Scope::All;
        }
        let reloaded = self.reload();
        self.report_error(reloaded);
        self.start_scan(ctx);
    }

    /// Replaces the list offered by the status bar's problems link.
    fn set_errors(&mut self, title: &str, errors: Vec<(PathBuf, String)>) {
        self.modals.retain(|modal| !matches!(modal, Modal::Errors));
        self.errors = (!errors.is_empty()).then(|| ErrorsDialog::new(title.to_owned(), errors));
    }

    /// Shows an error; keeps the app running.
    fn report_error(&mut self, result: Result<()>) {
        if let Err(e) = result {
            eprintln!("error: {e:#}");
            self.notify(ToastKind::Error, format!("Error: {e:#}"));
        }
    }

    /// Shows `text` in the status bar and as a toast.
    fn notify(&mut self, kind: ToastKind, text: impl Into<String>) {
        let text = text.into();
        self.toasts.push(kind, text.clone());
        self.status = text;
    }

    fn handle_tree_action(&mut self, action: TreeAction, ctx: &egui::Context) {
        match action {
            TreeAction::Select(scope) => {
                self.pull_list_open = false;
                self.table.sort_for_scope(&scope);
                self.filter.scope = scope;
                // Picking a folder means "show me this folder", not "search within it".
                self.filter.search.clear();
                self.refresh_visible();
            }
            TreeAction::Refresh(folder) => self.refresh(ctx, folder),
            TreeAction::CheckSeries(folder) => self.open_series_check(ctx, folder),
            TreeAction::Stats(folder) => self.open_stats(folder),
            TreeAction::CheckArchives(folder) => self.open_health(ctx, folder),
            TreeAction::FindBadPages(folder) => self.open_bad_pages(ctx, folder),
            TreeAction::PullList => self.open_pull_list(ctx),
            TreeAction::TidyUpAll => {
                let paths = self.comics.iter().filter(|c| self.to_tidy.contains(&c.path)).map(|c| c.path.clone()).collect();
                self.open_tidy_up(paths);
            }
            TreeAction::Follow { series, follow } => self.set_following(ctx, &series, follow),
            TreeAction::StoryArcs(folder) => self.open_story_arcs(&folder),
            TreeAction::RemoveRoot(root) => self.remove_root(ctx, &root),
            TreeAction::SetKind(root, kind) => self.set_root_kind(&root, kind),
            TreeAction::OpenInFileManager(dir) => self.open_dir(&dir),
        }
    }

    fn handle_comic_action(&mut self, action: ComicAction, ctx: &egui::Context) {
        match action {
            ComicAction::EditInfo(paths) => self.open_editor(ctx, paths),
            ComicAction::ConvertToCbz(paths) => self.convert_to_cbz(ctx, paths),
            ComicAction::CompressAvif(paths) => self.open_compress_dialog(paths),
            ComicAction::EditPages(path) => self.open_page_editor(ctx, &path, false),
            ComicAction::LookUp(paths) => self.open_lookup(ctx, paths),
            ComicAction::AddMetronDetails(paths) => self.open_metron_fill(ctx, paths),
            ComicAction::TidyUp(paths) => self.open_tidy_up(paths),
            ComicAction::MarkTidied(paths) => self.mark_tidied(paths),
            ComicAction::ShowInLibrary(path) => self.show_comic(&path),
            ComicAction::OpenInFileManager(dir) => self.open_dir(&dir),
        }
    }

    fn open_dir(&mut self, dir: &Path) {
        self.report_error(open_in_file_manager(dir).map_err(Into::into));
    }

    // ----- layout -----

    /// File, Comic, View, Tools and Help menus. Returns an action on the
    /// selected comics, if one was picked.
    fn menu_bar(&mut self, ui: &mut egui::Ui) -> Option<ComicAction> {
        let mut action = None;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| self.file_menu(ui));
            ui.menu_button("Comic", |ui| {
                action = self.comic_menu(ui);
                if action.is_some() {
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| self.view_menu(ui));
            ui.menu_button("Tools", |ui| self.tools_menu(ui));
            ui.menu_button("Help", |ui| {
                if ui.add(icons::button("help-about", "", "About Pullbox")).clicked() {
                    ui.close();
                    self.modals.push(Modal::About(AboutDialog::new(self.db_path.clone())));
                }
            });
        });
        action
    }

    fn file_menu(&mut self, ui: &mut egui::Ui) {
        if ui.add(icons::button("folder-new", "", "Add Library Folder…")).clicked() {
            ui.close();
            self.add_folder();
        }
        let can_scan = self.busy_reason().is_none() && !self.roots.is_empty();
        if ui.add_enabled(can_scan, icons::button("view-refresh", "", "Refresh Library")).clicked() {
            ui.close();
            self.start_scan(ui.ctx());
        }
        ui.separator();
        if ui.add(icons::button("configure", "", "Settings…")).clicked() {
            ui.close();
            self.open_settings(None);
        }
        ui.separator();
        if ui.add(icons::button("application-exit", "", "Quit")).clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// The same actions as the toolbar and a comic's context menu, on the
    /// selected comics.
    fn comic_menu(&mut self, ui: &mut egui::Ui) -> Option<ComicAction> {
        let showing_comics = !self.pull_list_open && !self.roots.is_empty();
        let disabled_reason = if !showing_comics {
            "Show the library first"
        } else if let Some(reason) = self.busy_reason() {
            reason
        } else if self.selection.is_empty() {
            "Select comics first"
        } else {
            ""
        };
        let enabled = disabled_reason.is_empty();
        let selected = || self.selection.paths_in_order(&self.comics, &self.visible);
        let item = |ui: &mut egui::Ui, icon: &str, label: &str, shortcut: &str| {
            ui.add_enabled(enabled, icons::button(icon, "", label).shortcut_text(shortcut))
                .on_disabled_hover_text(disabled_reason)
                .clicked()
        };

        if item(ui, "document-edit", "Edit Info…", "Ctrl+I") {
            return Some(ComicAction::EditInfo(selected()));
        }
        if item(ui, "globe", "Look Up…", "") {
            return Some(ComicAction::LookUp(selected()));
        }
        let metron = ui
            .add_enabled(enabled, icons::button("tag-new", "", METRON_DETAILS_LABEL))
            .on_hover_text(METRON_DETAILS_HOVER)
            .on_disabled_hover_text(disabled_reason);
        if metron.clicked() {
            return Some(ComicAction::AddMetronDetails(selected()));
        }
        // Pages can only be edited one CBZ at a time.
        let one_cbz = match selected().as_slice() {
            [path] => self.comics.iter().find(|c| &c.path == path).filter(|c| c.format == Format::Cbz).map(|c| c.path.clone()),
            _ => None,
        };
        let pages = ui
            .add_enabled(enabled && one_cbz.is_some(), icons::button("document-multiple", "", "Edit Pages…"))
            .on_disabled_hover_text(if enabled { "Select one CBZ comic" } else { disabled_reason });
        if pages.clicked() {
            return one_cbz.map(ComicAction::EditPages);
        }
        ui.separator();
        let tidy = ui
            .add_enabled(enabled, icons::button("edit-clear-all", "", TIDY_UP_LABEL))
            .on_hover_text(TIDY_UP_HOVER)
            .on_disabled_hover_text(disabled_reason);
        if tidy.clicked() {
            return Some(ComicAction::TidyUp(selected()));
        }
        let any_to_tidy = selected().iter().any(|p| self.to_tidy.contains(p));
        if any_to_tidy && item(ui, "checkmark", "Mark as Tidied", "") {
            return Some(ComicAction::MarkTidied(selected()));
        }
        if item(ui, "convert", "Convert to CBZ", "") {
            return Some(ComicAction::ConvertToCbz(selected()));
        }
        if item(ui, "archive-insert", "Compress to AVIF…", "") {
            return Some(ComicAction::CompressAvif(selected()));
        }
        ui.separator();
        let first = selected().into_iter().next();
        let in_folder = first.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        if ui
            .add_enabled(showing_comics && in_folder.is_some(), icons::button("folder-open", "", "Show in File Manager"))
            .clicked()
        {
            return in_folder.map(ComicAction::OpenInFileManager);
        }
        ui.separator();
        let can_select = showing_comics && !self.visible.is_empty();
        if ui.add_enabled(can_select, icons::button("edit-select-all", "", "Select All").shortcut_text("Ctrl+A")).clicked() {
            ui.close();
            self.selection.select_all(&self.comics, &self.visible);
        }
        None
    }

    fn view_menu(&mut self, ui: &mut egui::Ui) {
        let in_library = !self.pull_list_open && !self.roots.is_empty() && self.filter.scope != Scope::ToTidy;
        for mode in [ViewMode::Grid, ViewMode::List] {
            let response = ui.add_enabled(in_library, egui::RadioButton::new(self.view_mode == mode, mode.label()));
            if response.clicked() {
                ui.close();
                self.view_mode = mode;
            }
        }
        ui.separator();
        let mut details = self.settings.show_details;
        if ui.add_enabled(in_library, egui::Checkbox::new(&mut details, "Details Pane")).changed() {
            ui.close();
            self.settings.show_details = details;
            self.settings_writer.submit(&self.settings);
        }
        ui.separator();
        let mut pull_list = self.pull_list_open;
        if ui.add_enabled(!self.comics.is_empty(), egui::Checkbox::new(&mut pull_list, "Pull List")).changed() {
            ui.close();
            if pull_list {
                self.open_pull_list(ui.ctx());
            } else {
                self.pull_list_open = false;
            }
        }
    }

    fn tools_menu(&mut self, ui: &mut egui::Ui) {
        let can_check = !self.comics.is_empty();
        if ui.add_enabled(can_check, icons::button("view-statistics", "", "Check Series…")).clicked() {
            ui.close();
            self.open_series_check(ui.ctx(), None);
        }
        if ui.add_enabled(can_check, icons::button("checkmark", "", "Check Archives…")).clicked() {
            ui.close();
            self.open_health(ui.ctx(), None);
        }
        if ui.add_enabled(can_check, icons::button("edit-find", "", "Bad Pages…")).clicked() {
            ui.close();
            self.open_bad_pages(ui.ctx(), None);
        }
        if ui.add_enabled(can_check, icons::button("office-chart-bar", "", "Library Stats…")).clicked() {
            ui.close();
            self.open_stats(None);
        }
    }

    /// Actions on the selected comics on the left; search and view options
    /// on the right.
    fn toolbar(&mut self, ui: &mut egui::Ui) -> Option<ComicAction> {
        let mut action = None;
        ui.horizontal(|ui| {
            // Labels only when there's room for them.
            let compact = ui.available_width() < 1000.0;
            let disabled_reason = self.busy_reason().or(self.selection.is_empty().then_some("Select comics first"));
            type MakeAction = fn(Vec<PathBuf>) -> ComicAction;
            let actions: [(&str, &str, &str, MakeAction); 5] = [
                ("document-edit", "Edit Info", "Edit the selected comics' info (Ctrl+I)", ComicAction::EditInfo),
                ("globe", "Look Up", "Look up the selected comics on ComicVine, or manga on AniList", ComicAction::LookUp),
                ("convert", "Convert", "Convert the selected comics to CBZ", ComicAction::ConvertToCbz),
                ("archive-insert", "Compress", "Compress the selected comics' pages to AVIF", ComicAction::CompressAvif),
                ("edit-clear-all", "Tidy Up", TIDY_UP_HOVER, ComicAction::TidyUp),
            ];
            for (i, (icon, label, tooltip, make)) in actions.into_iter().enumerate() {
                if i == 2 || i == 4 {
                    ui.separator();
                }
                let text = if compact && icons::image(icon).is_some() { "" } else { label };
                let response = ui
                    .add_enabled(disabled_reason.is_none(), icons::button(icon, "", text))
                    .on_hover_text(tooltip)
                    .on_disabled_hover_text(disabled_reason.unwrap_or_default());
                if response.clicked() {
                    action = Some(make(self.selection.paths_in_order(&self.comics, &self.visible)));
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.details_toggle(ui);
                ui.add_space(4.0);
                self.view_switch(ui);
                if self.view_mode == ViewMode::Grid {
                    ui.add_space(8.0);
                    ui.add(
                        egui::Slider::new(
                            &mut self.grid.cell_width,
                            comic_grid::MIN_CELL_WIDTH..=comic_grid::MAX_CELL_WIDTH,
                        )
                        .show_value(false),
                    )
                    .on_hover_text("Cover size");
                }
                ui.add_space(8.0);
                self.search_box(ui);
            });
        });
        action
    }

    fn search_box(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width().clamp(120.0, 340.0);
        let hint = "Search series, title, publisher, writer, file…";
        let search = widgets::search_field(ui, &mut self.filter.search, "comic_search", hint, width)
            .on_hover_text("Ctrl+F");
        let find = !self.modal_open() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F));
        if find {
            search.request_focus();
        }
        let escape = (search.has_focus() || search.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Escape));
        if escape && !self.filter.search.is_empty() {
            self.filter.search.clear();
            self.refresh_visible();
        } else if search.changed() {
            let needle = self.filter.search.trim().to_lowercase();
            if needle.starts_with(&self.last_search) {
                self.visible.retain(|&i| self.comics[i].matches(&needle));
                self.last_search = needle;
            } else {
                self.refresh_visible();
            }
        }
    }

    fn details_toggle(&mut self, ui: &mut egui::Ui) {
        let shown = self.settings.show_details;
        let tone = if shown { Tone::Selected } else { Tone::Normal };
        let button = icons::button_toned("documentinfo", "ℹ", "Details", tone).selected(shown).frame_when_inactive(true);
        if ui.add(button).on_hover_text("Show or hide the details pane").clicked() {
            self.settings.show_details = !shown;
            self.settings_writer.submit(&self.settings);
        }
    }

    /// List and Covers as one two-part button, laid out right to left.
    fn view_switch(&mut self, ui: &mut egui::Ui) {
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let r = ui.visuals().widgets.inactive.corner_radius.nw;
            let modes = [
                (ViewMode::Grid, "view-list-icons", "▦", egui::CornerRadius { nw: 0, sw: 0, ne: r, se: r }),
                (ViewMode::List, "view-list-details", "☰", egui::CornerRadius { nw: r, sw: r, ne: 0, se: 0 }),
            ];
            for (mode, icon, glyph, corners) in modes {
                let selected = self.view_mode == mode;
                let tone = if selected { Tone::Selected } else { Tone::Normal };
                let button = icons::button_toned(icon, glyph, mode.label(), tone)
                    .selected(selected)
                    .frame_when_inactive(true)
                    .corner_radius(corners);
                if ui.add(button).clicked() {
                    self.view_mode = mode;
                }
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(format!("{} comics", self.visible.len()));
            // Only those shown: comics tidied off To Tidy stay selected.
            let selected = if self.selection.is_empty() {
                0
            } else {
                self.visible.iter().filter(|&&i| self.selection.contains(&self.comics[i].path)).count()
            };
            if selected > 0 {
                ui.separator();
                ui.label(format!("{selected} selected"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(job) = &self.job {
                    let cancelling = job.handle.is_cancelling();
                    if ui.add_enabled(!cancelling, egui::Button::new("Cancel")).clicked() {
                        job.handle.cancel();
                    }
                    let text = format!("{} {}/{}", job.handle.kind.title(), job.done, job.total);
                    progress_bar(ui, 200.0, job_fraction(job.done, job.total, job.comic), &text);
                    let cancel_text =
                        if self.quit_when_idle { "Quitting after current comic…" } else { "Cancelling after current comic…" };
                    ui.label(match job.comic {
                        _ if cancelling => cancel_text.to_owned(),
                        Some((stage, done)) => format!("{} — {}", job.current, comic_progress(stage, done)),
                        None => job.current.clone(),
                    });
                } else if let Some(scan) = &self.scan {
                    if scan.total == 0 {
                        // Still finding the comics; there's nothing to count yet.
                        ui.spinner();
                    } else {
                        progress_bar(ui, 200.0, fraction(scan.done, scan.total), &format!("{}/{}", scan.done, scan.total));
                    }
                }
                if let Some(run) = self.tidy.as_ref().and_then(|t| t.run.as_ref())
                    && let Some(step) = run.current_step()
                {
                    let (number, total) = run.progress();
                    ui.label(format!("Tidy Up {number}/{total}: {}", step.title()));
                    ui.separator();
                }
                if let Some(errors) = &self.errors {
                    let icon = icons::image("dialog-warning");
                    let text = match errors.count() {
                        1 => "1 problem".to_owned(),
                        n => format!("{n} problems"),
                    };
                    let text = if icon.is_some() { text } else { format!("⚠ {text}") };
                    if ui.link(text).on_hover_text("Show details").clicked() {
                        self.modals.push(Modal::Errors);
                    }
                    if let Some(icon) = icon {
                        ui.add(icon);
                    }
                }
                ui.label(self.scan.as_ref().map_or(&self.status, |scan| &scan.label));
            });
        });
    }

    fn tree_filter_box(&mut self, ui: &mut egui::Ui) {
        // One row, laid out right-to-left so the clear button is placed first
        // and the text box fills exactly the space left. (Sizing the box from
        // the panel width made the panel grow every frame; a bare right-to-left
        // layout would claim the panel's whole height.)
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let clear_button = icons::button("edit-clear-locationbar-rtl", "✖", "").frame(false);
                let clear = !self.tree_filter.is_empty() && ui.add(clear_button).on_hover_text("Clear").clicked();
                let response =
                    widgets::search_field(ui, &mut self.tree_filter, "tree_filter", "Filter folders…", f32::INFINITY);
                let escape = response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
                if escape || clear {
                    self.tree_filter.clear();
                }
            });
        });
    }

    /// Show scan activity in the two views people check for downloads.
    /// Returns true if the notice takes the place of an empty view.
    fn scan_notice(&self, ui: &mut egui::Ui) -> bool {
        let text = match &self.scan {
            Some(scan) if scan.total == 0 => "Looking for new comics…".to_owned(),
            Some(scan) if scan.done == scan.total => "Updating library…".to_owned(),
            Some(scan) => format!("Reading comics… {} of {}", scan.done, scan.total),
            None if self.watch.as_ref().is_some_and(LibraryWatch::pending) => "Library changes detected. Refresh pending…".to_owned(),
            None => return false,
        };
        if self.visible.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 3.0);
                ui.spinner();
                ui.heading(text);
            });
        } else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.strong(text);
            });
            ui.separator();
        }
        self.visible.is_empty()
    }

    /// The To Tidy page: Tidy Up at the top, the comics' covers below.
    fn show_to_tidy(&mut self, ui: &mut egui::Ui) -> Option<ComicAction> {
        let shown: Vec<&ComicRecord> = self.visible.iter().map(|&i| &self.comics[i]).collect();
        let counts = ToTidyCounts {
            comics: shown.len(),
            to_convert: shown.iter().filter(|c| c.needs_cbz_conversion()).count(),
            uncompressed: shown.iter().filter(|c| !c.compressed).count(),
            selected: shown.iter().filter(|c| self.selection.contains(&c.path)).count(),
        };
        let all: Vec<PathBuf> = shown.iter().map(|c| c.path.clone()).collect();
        let busy = self.busy_reason();
        let action = match to_tidy_page::header(ui, counts, busy, &mut self.grid.cell_width) {
            Some(ToTidyAction::TidyAll) => Some(ComicAction::TidyUp(all)),
            Some(ToTidyAction::TidySelected) => {
                Some(ComicAction::TidyUp(self.selection.paths_in_order(&self.comics, &self.visible)))
            }
            Some(ToTidyAction::MarkSelectedTidied) => {
                Some(ComicAction::MarkTidied(self.selection.paths_in_order(&self.comics, &self.visible)))
            }
            None => None,
        };
        if self.scan_notice(ui) {
            return action;
        }
        if counts.comics == 0 {
            to_tidy_page::empty_hint(ui);
            return action;
        }
        ui.add_space(6.0);
        action.or(self.comic_view(ui, ViewMode::Grid))
    }

    /// Draws the list or grid of comics.
    fn comic_view(&mut self, ui: &mut egui::Ui, mode: ViewMode) -> Option<ComicAction> {
        let scroll_to = self
            .scroll_to
            .take()
            .and_then(|path| self.visible.iter().position(|&i| self.comics[i].path == path));
        let mut view = ComicView {
            comics: &self.comics,
            visible: &self.visible,
            selection: &mut self.selection,
            roots: &self.roots,
            folder: self.filter.scope.folder().filter(|_| self.filter.search.trim().is_empty()),
            to_tidy: &self.to_tidy,
        };
        match mode {
            ViewMode::Grid => self.grid.show(ui, &mut view, &mut self.thumbnails, scroll_to),
            ViewMode::List => {
                let response = self.table.show(ui, &mut view, scroll_to);
                if response.sort_changed {
                    self.table.sort(&self.comics, &mut self.visible);
                }
                if response.columns_changed {
                    self.settings.hidden_columns = self.table.hidden_columns();
                    self.settings_writer.submit(&self.settings);
                }
                response.action
            }
        }
    }

    fn empty_library_hint(&mut self, ui: &mut egui::Ui) {
        ui.centered_and_justified(|ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 3.0);
                ui.heading("Your library is empty");
                ui.add_space(8.0);
                if ui.button("Add Library Folder…").clicked() {
                    self.add_folder();
                }
            });
        });
    }
}

impl eframe::App for PullboxApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        theme::reload_if_changed(&ctx);
        while let Some(error) = self.settings_writer.error() {
            self.report_error(Err(error));
        }
        self.poll_scan();
        self.poll_job(&ctx);
        self.poll_pull_list();
        self.thumbnails.begin_frame(&ctx);
        if !self.modal_open() && ctx.input(|i| i.key_pressed(egui::Key::F5)) {
            self.refresh(&ctx, self.filter.scope.folder().map(Path::to_path_buf));
        }
        self.poll_watch(&ctx);

        let panel_fill = ui.visuals().panel_fill;
        let bar = |margin: egui::Margin| egui::Frame::new().fill(panel_fill).inner_margin(margin);
        let menu_action =
            egui::Panel::top("menu_bar").frame(bar(egui::Margin::symmetric(8, 3))).show(ui, |ui| self.menu_bar(ui)).inner;
        if let Some(action) = menu_action {
            self.handle_comic_action(action, &ctx);
        }
        let status_bar = egui::Panel::bottom("status_bar")
            .frame(bar(egui::Margin::symmetric(10, 5)))
            .show(ui, |ui| self.status_bar(ui));

        // Capped so the comic pane always stays visible, even if a saved
        // width from an earlier session is too large.
        let max_tree_width = (ui.available_width() * 0.5).max(200.0);
        let tree_action = egui::Panel::left("library_tree")
            .resizable(true)
            .default_size(260.0)
            .size_range(160.0..=max_tree_width)
            .frame(bar(egui::Margin::same(10)))
            .show(ui, |ui| {
                ui.label(egui::RichText::new("LIBRARY").small().family(theme::bold()).weak());
                ui.add_space(2.0);
                self.tree_filter_box(ui);
                let subfolders = ui
                    .checkbox(&mut self.filter.include_subfolders, "Include subfolders")
                    .on_hover_text("Also show comics in the selected folder's subfolders");
                if subfolders.changed() {
                    self.refresh_visible();
                }
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let reveal = self.tree_reveal.take();
                        self.tree.show(ui, &self.filter.scope, self.pull_list_open, &self.tree_filter, reveal.as_deref())
                    })
                    .inner
            })
            .inner;
        if let Some(action) = tree_action {
            self.handle_tree_action(action, &ctx);
        }

        // Added after the tree, so it spans only the comic and details panes.
        // The pull list takes the place of all three.
        let pull_list = self.pull_list_open && self.pull_list.is_some();
        // To Tidy has its own page in place of the toolbar and details pane.
        let to_tidy = !pull_list && !self.roots.is_empty() && self.filter.scope == Scope::ToTidy;
        let mut actions = Vec::new();
        if !self.roots.is_empty() && !pull_list && !to_tidy {
            let toolbar = egui::Panel::top("toolbar").frame(bar(egui::Margin::symmetric(10, 8)));
            actions.extend(toolbar.show(ui, |ui| self.toolbar(ui)).inner);
        }

        if self.settings.show_details && !self.roots.is_empty() && !pull_list && !to_tidy {
            // Fixed, so it doesn't change size as different comics are selected.
            let details = egui::Panel::right("details")
                .resizable(false)
                .exact_size(DETAILS_WIDTH)
                .frame(bar(egui::Margin::same(12)))
                .show(ui, |ui| {
                    let selected: Vec<&ComicRecord> = self
                        .visible
                        .iter()
                        .map(|&i| &self.comics[i])
                        .filter(|c| self.selection.contains(&c.path))
                        .collect();
                    self.details.show(ui, &selected, &mut self.thumbnails)
                });
            actions.extend(details.inner);
        }

        // The comics sit on the scheme's view background, like a list in a KDE app.
        let view_frame = egui::Frame::new().fill(theme::palette().view_bg).inner_margin(egui::Margin {
            left: 4,
            top: 4,
            ..Default::default()
        });
        egui::CentralPanel::default().frame(view_frame).show(ui, |ui| {
            if pull_list {
                egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 8, top: 8, bottom: 0 }).show(ui, |ui| self.show_pull_list(ui));
                return;
            }
            if self.roots.is_empty() {
                self.empty_library_hint(ui);
                return;
            }
            if to_tidy {
                let page = egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 8, top: 8, bottom: 0 });
                actions.extend(page.show(ui, |ui| self.show_to_tidy(ui)).inner);
                return;
            }
            if self.filter.scope == Scope::Recent && self.scan_notice(ui) {
                return;
            }
            actions.extend(self.comic_view(ui, self.view_mode));
        });
        // The panes sit behind any open dialog; ignore them meanwhile.
        if !self.modal_open() {
            for action in actions {
                self.handle_comic_action(action, &ctx);
            }
        }

        self.poll_reading(&ctx);
        self.show_tidy(&ctx);
        self.show_series_check(&ctx);
        self.show_health(&ctx);
        self.show_bad_pages(&ctx);
        if let Some(stats) = &mut self.stats && !stats.show(&ctx) {
            self.stats = None;
        }
        // Last, as those above can open one.
        self.show_modal(&ctx);
        self.handle_close_request(&ctx);
        self.toasts.show(&ctx, status_bar.response.rect.height());
    }
}

/// "the whole library", or "“Batman” and its subfolders".
fn scope_label(folder: Option<&Path>) -> String {
    match folder {
        Some(folder) => {
            let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy();
            format!("“{name}” and its subfolders")
        }
        None => "the whole library".to_owned(),
    }
}

fn describe_scan(report: &ScanReport) -> String {
    let mut text = format!("Scan complete: {} updated, {} removed", report.updated, report.removed);
    if !report.errors.is_empty() {
        text += &format!(", {} unreadable", report.errors.len());
        for (path, error) in &report.errors {
            eprintln!("unreadable: {}: {error}", path.display());
        }
    }
    if !report.unavailable.is_empty() {
        text += &format!(", {} folder(s) not found", report.unavailable.len());
    }
    if !report.emptied.is_empty() {
        text += &format!(", {} folder(s) empty", report.emptied.len());
    }
    text
}

/// Unreadable comics, then missing and empty library folders.
fn scan_errors(report: &ScanReport) -> Vec<(PathBuf, String)> {
    let missing = "Library folder not found or not readable. Its comics stay in the library until it's back.";
    let mut errors = report.errors.clone();
    errors.extend(report.unavailable.iter().map(|root| (root.clone(), missing.to_owned())));
    let emptied = "No comics found here any more. If it's on a drive that isn't mounted, mount it and scan again. \
                   Its comics stay in the library until then. If you've deleted them, remove the folder from the library.";
    errors.extend(report.emptied.iter().map(|root| (root.clone(), emptied.to_owned())));
    errors
}

fn describe_job(kind: JobKind, report: &JobReport) -> String {
    let title = kind.title();
    let mut text = format!("{title}: {} done", report.succeeded);
    if kind == JobKind::CompressAvif && report.bytes_before > 0 {
        let saved = report.bytes_before.saturating_sub(report.bytes_after);
        let percent = saved as f64 / report.bytes_before as f64 * 100.0;
        text += &format!(
            // Plain "->": the default egui font has no arrow glyph.
            " ({} -> {}, saved {percent:.0}%)",
            format_bytes(report.bytes_before),
            format_bytes(report.bytes_after)
        );
    }
    if report.cancelled {
        text += ", cancelled";
    }
    if !report.errors.is_empty() {
        text += &format!(", {} failed", report.errors.len());
        for (path, error) in &report.errors {
            eprintln!("{title} failed: {}: {error}", path.display());
        }
    }
    text
}

fn fraction(done: usize, total: usize) -> f32 {
    if total == 0 { 0.0 } else { done as f32 / total as f32 }
}


