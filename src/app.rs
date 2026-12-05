//! Top-level application state and window layout.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::anilist::MangaLookup;
use crate::archive::{self, Format};
use crate::bad_pages::{self, NewBadPage};
use crate::comicvine::Lookup;
use crate::convert::{self, CompressOptions, Rewrite};
use crate::jobs::{self, JobEvent, JobHandle, JobKind, JobReport};
use crate::library::scanner::{self, ScanEvent, ScanHandle, ScanReport};
use crate::library::metron_check::{self, Found};
use crate::library::series_check::{self, MetronFacts};
use crate::library::{ComicRecord, Database, LibraryKind, Root, kind_of, pull_list, stats};
use crate::ui::{
    ALREADY_COMPRESSED, AboutDialog, AddFolderDialog, AddFolderOutcome, AniListDialog, AniListTarget, BadPagesDialog, BadPagesOutcome, ComicAction, ComicGrid, ComicTable, ComicVineDialog, ComicVineTarget, ComicView, CompressDialog, CompressOutcome,
    DetailsPane, EditorOutcome, ErrorsDialog, FieldValues, FolderTree, HealthDialog, HealthOutcome, InfoEditor, PageEditor,
    MetronAccess, PageEditorOutcome, PullListOutcome, PullListView, QuitOutcome, Scope, ScrapeOutcome,
    ArcsOutcome, Selection, SeriesCheckDialog, SeriesCheckOutcome, SettingsDialog, SettingsOutcome, StatsDialog,
    StoryArcsDialog, ToastKind, Toasts,
    TreeAction, comic_grid, progress_bar,
    show_quit_dialog, widgets,
};
use crate::icons::{self, Tone};
use crate::metron;
use crate::ui::comic_actions::METRON_DETAILS_HOVER;
use crate::settings::{Settings, ViewMode};
use crate::theme;
use crate::thumbnails::Thumbnails;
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
    /// Comics added at or after this time (seconds since the Unix epoch)
    /// count as recently added.
    recent_since: i64,

    settings: Settings,

    editor: Option<InfoEditor>,
    comicvine_dialog: Option<ComicVineDialog>,
    anilist_dialog: Option<AniListDialog>,
    /// The ComicVine or AniList dialog was opened from the editor and fills
    /// its form instead of saving.
    lookup_fills_editor: bool,
    settings_dialog: Option<SettingsDialog>,
    compress_dialog: Option<CompressDialog>,
    series_check: Option<SeriesCheckDialog>,
    health: Option<HealthDialog>,
    bad_pages: Option<BadPagesDialog>,
    page_editor: Option<PageEditor>,
    /// Kept once made, so a check carries on while the library is shown.
    pull_list: Option<PullListView>,
    /// The pull list is shown in place of the comics.
    pull_list_open: bool,
    stats: Option<StatsDialog>,
    story_arcs: Option<StoryArcsDialog>,
    about: Option<AboutDialog>,
    add_folder: Option<AddFolderDialog>,
    /// A comic to scroll into view in the list or grid next frame.
    scroll_to: Option<PathBuf>,
    /// A folder to expand the tree to and scroll into view next frame.
    tree_reveal: Option<PathBuf>,
    /// Last used compression settings, offered again next time.
    compress_options: CompressOptions,

    scan: Option<ScanProgress>,
    job: Option<JobProgress>,
    status: String,
    toasts: Toasts,
    /// What the last scan or job couldn't process, offered from the status bar.
    errors: Option<ErrorsDialog>,
    show_errors: bool,
    /// The user tried to quit while a job was running and is being asked.
    confirm_quit: bool,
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
    done: usize,
    total: usize,
}

struct JobProgress {
    handle: JobHandle,
    done: usize,
    total: usize,
    current: String,
}

impl PullboxApp {
    pub fn new(db_path: PathBuf, ctx: &egui::Context) -> Result<Self> {
        let db = Database::open(&db_path)?;
        let settings = Settings::load();
        let mut app = Self {
            db_path,
            db,
            roots: Vec::new(),
            comics: Vec::new(),
            tree: FolderTree::default(),
            tree_filter: String::new(),
            table: ComicTable::default(),
            grid: ComicGrid::default(),
            details: DetailsPane::default(),
            view_mode: settings.default_view,
            selection: Selection::default(),
            thumbnails: Thumbnails::new(ctx),
            filter: Filter {
                scope: Scope::All,
                include_subfolders: true,
                search: String::new(),
            },
            visible: Vec::new(),
            recent_since: 0,
            settings,
            editor: None,
            comicvine_dialog: None,
            anilist_dialog: None,
            lookup_fills_editor: false,
            settings_dialog: None,
            compress_dialog: None,
            series_check: None,
            health: None,
            bad_pages: None,
            page_editor: None,
            pull_list: None,
            pull_list_open: false,
            stats: None,
            story_arcs: None,
            about: None,
            add_folder: None,
            scroll_to: None,
            tree_reveal: None,
            compress_options: CompressOptions::default(),
            scan: None,
            job: None,
            status: String::new(),
            toasts: Toasts::default(),
            errors: None,
            show_errors: false,
            confirm_quit: false,
            quit_when_idle: false,
        };
        app.table.set_hidden_columns(&app.settings.hidden_columns);
        app.reload()?;
        Ok(app)
    }

    /// Reloads everything from the database and rebuilds derived views.
    fn reload(&mut self) -> Result<()> {
        self.roots = self.db.roots()?;
        self.comics = self.db.all_comics()?;
        self.recent_since = now_secs() - i64::from(self.settings.recent_days) * 86_400;
        self.tree = FolderTree::build(&self.roots, &self.comics, self.recent_since);
        self.update_pull_count()?;
        if let Some(pull_list) = &mut self.pull_list {
            pull_list.update_comics(&self.db, &self.comics, &self.roots)?;
        }
        if let Some(bad_pages) = &mut self.bad_pages {
            bad_pages.library_changed(&self.comics);
        }
        self.refresh_visible();
        Ok(())
    }

    /// Counts the pull list's new issues for the sidebar, and marks the
    /// followed series in the folders' menus.
    fn update_pull_count(&mut self) -> Result<()> {
        let follows = self.db.follows()?;
        let count = if follows.is_empty() {
            0
        } else {
            let owned = pull_list::owned_issues(&self.comics);
            let manga = pull_list::manga_series(&self.comics, &self.roots);
            pull_list::report(&follows, &self.db.listings()?, &owned, &manga, &today()).new_count()
        };
        self.tree.set_pull_count(count);
        self.tree.set_followed(&follows.into_iter().map(|f| f.key).collect());
        Ok(())
    }

    /// Follows a series on the pull list from a folder's menu, or stops.
    fn set_following(&mut self, ctx: &egui::Context, series: &pull_list::SeriesKey, follow: bool) {
        let result = if follow { self.db.follow(series) } else { self.db.unfollow(series) };
        if let Err(e) = result {
            return self.report_error(Err(e));
        }
        if let Some(view) = &mut self.pull_list {
            let changed = view.follows_changed(&self.db, ctx);
            self.report_error(changed);
        }
        let counted = self.update_pull_count();
        self.report_error(counted);
        let name = series.label();
        let text = match (follow, self.pull_list.is_some()) {
            (true, true) => format!("Following “{name}” in the Pull List"),
            (true, false) => format!("Following “{name}”. The Pull List checks it when it's next opened"),
            (false, _) => format!("No longer following “{name}”"),
        };
        self.notify(ToastKind::Info, text);
    }

    fn refresh_visible(&mut self) {
        let needle = self.filter.search.trim().to_lowercase();
        self.visible = self
            .comics
            .iter()
            .enumerate()
            .filter(|(_, c)| self.in_selected_folder(c))
            .filter(|(_, c)| needle.is_empty() || c.matches(&needle))
            .map(|(i, _)| i)
            .collect();
        self.table.sort(&self.comics, &mut self.visible);
    }

    fn in_selected_folder(&self, comic: &ComicRecord) -> bool {
        match &self.filter.scope {
            Scope::All => true,
            Scope::Recent => comic.added >= self.recent_since,
            Scope::Folder(folder) if self.filter.include_subfolders => comic.path.starts_with(folder),
            Scope::Folder(folder) => comic.folder() == folder,
        }
    }

    /// Rescans every library folder.
    pub fn start_scan(&mut self, ctx: &egui::Context) {
        self.refresh(ctx, None);
    }

    /// Re-reads `folder` (or the whole library) from disk: picks up new,
    /// changed and deleted comics.
    fn refresh(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        if self.scan.is_some() {
            self.notify(ToastKind::Info, "Already scanning");
            return;
        }
        let (folders, label) = match folder {
            Some(folder) => {
                let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned();
                (vec![folder], format!("Refreshing {name}…"))
            }
            None => (self.roots.iter().map(|r| r.path.clone()).collect(), "Scanning library…".to_owned()),
        };
        if folders.is_empty() {
            return;
        }
        let ctx = ctx.clone();
        let handle = scanner::start(self.db_path.clone(), folders, move || ctx.request_repaint());
        self.scan = Some(ScanProgress { handle, done: 0, total: 0 });
        self.status = label;
    }

    fn poll_scan(&mut self) {
        let Some(scan) = &mut self.scan else { return };
        let mut finished = None;
        while let Ok(event) = scan.handle.events.try_recv() {
            match event {
                ScanEvent::Progress { done, total } => {
                    scan.done = done;
                    scan.total = total;
                }
                ScanEvent::Finished(result) => finished = Some(result),
            }
        }

        if let Some(result) = finished {
            self.scan = None;
            let scanned = result.is_ok();
            match result {
                Ok(report) => {
                    let status = describe_scan(&report);
                    let problems = !report.errors.is_empty() || !report.unavailable.is_empty();
                    self.set_errors("Problems found while scanning", scan_errors(report));
                    // A routine scan that found nothing wrong isn't worth interrupting for.
                    if problems { self.notify(ToastKind::Warning, status) } else { self.status = status }
                }
                Err(e) => self.notify(ToastKind::Error, format!("Scan failed: {e:#}")),
            }
            let reloaded = self.reload();
            if scanned && reloaded.is_ok() {
                self.thumbnails.prune_cache(&self.comics);
            }
            self.report_error(reloaded);
        }
    }

    fn poll_job(&mut self) {
        let Some(job) = &mut self.job else { return };
        let mut finished = None;
        while let Ok(event) = job.handle.events.try_recv() {
            match event {
                JobEvent::Progress { done, total, current } => {
                    job.done = done;
                    job.total = total;
                    job.current = current;
                }
                JobEvent::Finished(result) => finished = Some(result),
            }
        }

        if let Some(result) = finished {
            let kind = job.handle.kind;
            self.job = None;
            match result {
                Ok(report) => {
                    let status = describe_job(kind, &report);
                    let toast = match (report.errors.is_empty(), report.cancelled) {
                        (false, _) => ToastKind::Warning,
                        (true, true) => ToastKind::Info,
                        (true, false) => ToastKind::Success,
                    };
                    self.set_errors(&format!("{} failed for some comics", kind.title()), report.errors);
                    self.notify(toast, status);
                }
                Err(e) => self.notify(ToastKind::Error, format!("{} failed: {e:#}", kind.title())),
            }
            let reloaded = self.reload();
            self.report_error(reloaded);
        }
    }

    // ----- metadata editing -----

    fn open_editor(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if self.job_running() {
            return;
        }

        let infos: Result<Vec<_>> = paths
            .iter()
            .map(|p| archive::read_comic_info(p).map_err(|e| e.context(p.display().to_string())))
            .collect();
        let infos = match infos {
            Ok(infos) => infos,
            Err(e) => return self.report_error(Err(e)),
        };

        let has_cbr = self
            .comics
            .iter()
            .any(|c| c.format == Format::Cbr && paths.contains(&c.path));
        let read_only = has_cbr.then(|| "CBR files are read-only — convert them to CBZ to edit".to_owned());

        let all_manga = paths.iter().all(|p| self.kind_of(p) == LibraryKind::Manga);
        let untagged = infos.iter().all(|info| info.get("Manga").is_none());
        let source = self.kind_of(&paths[0]).lookup_source();
        let mut editor = InfoEditor::new(paths, &infos, read_only, source);
        if all_manga && untagged {
            // Offered as an unsaved change, so it's visible and can be undone.
            editor.fill(&[("Manga", MANGA_DEFAULT.to_owned())]);
        }
        self.editor = Some(editor);
    }

    /// Writes metadata changes, which may differ per comic, in the background.
    fn save_info(&mut self, ctx: &egui::Context, edits: Vec<(PathBuf, FieldValues)>) {
        let targets = edits.iter().map(|(path, _)| path.clone()).collect();
        let edits: HashMap<PathBuf, FieldValues> = edits.into_iter().collect();
        let work = move |path: &Path| {
            let mut info = archive::read_comic_info(path)?;
            for (name, value) in edits.get(path).into_iter().flatten() {
                info.set(name, value);
            }
            archive::write_comic_info(path, &info)?;
            ComicRecord::load(path)
        };
        self.start_job(ctx, JobKind::SaveInfo, targets, work);
    }

    // ----- ComicVine and AniList -----

    /// Looks comics up on ComicVine, or manga on AniList.
    fn open_lookup(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if self.job_running() || paths.is_empty() {
            return;
        }
        let manga = paths.iter().filter(|p| self.kind_of(p) == LibraryKind::Manga).count();
        match manga {
            0 => self.open_comicvine(ctx, paths),
            n if n == paths.len() => self.open_anilist(ctx, paths),
            _ => self.notify(ToastKind::Info, "Look up comics and manga separately"),
        }
    }

    /// The comics at `paths` that can be written, in the user's (display)
    /// order. CBRs can't be, so they're skipped with a warning.
    fn writable_comics(&mut self, paths: &[PathBuf]) -> Vec<ComicRecord> {
        let by_path: HashMap<&Path, &ComicRecord> = self.comics.iter().map(|c| (c.path.as_path(), c)).collect();
        let comics: Vec<&ComicRecord> = paths.iter().filter_map(|p| by_path.get(p.as_path()).copied()).collect();
        let writable: Vec<ComicRecord> = comics.iter().filter(|c| c.format != Format::Cbr).map(|&c| c.clone()).collect();
        let skipped = comics.len() - writable.len();
        if skipped > 0 {
            self.notify(ToastKind::Warning, format!("Skipped {skipped} CBR file(s) — convert them to CBZ first"));
        }
        writable
    }

    fn open_comicvine(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        let Some(api_key) = self.comicvine_api_key() else { return };
        let targets: Vec<ComicVineTarget> = self
            .writable_comics(&paths)
            .iter()
            .map(|c| ComicVineTarget { path: c.path.clone(), file_name: c.file_name(), lookup: Lookup::for_comic(c) })
            .collect();
        if targets.is_empty() {
            return;
        }
        let ignored = self.settings.comicvine_ignored_publishers.clone();
        self.comicvine_dialog = Some(ComicVineDialog::new(targets, api_key, ignored, "Apply", ctx));
        self.lookup_fills_editor = false;
    }

    fn open_anilist(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        let targets: Vec<AniListTarget> = self
            .writable_comics(&paths)
            .iter()
            .map(|c| AniListTarget { path: c.path.clone(), file_name: c.file_name(), lookup: MangaLookup::for_comic(c) })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.anilist_dialog = Some(AniListDialog::new(targets, "Apply", ctx));
        self.lookup_fills_editor = false;
    }

    /// Looks up the comic being edited, searching with the form's current values.
    fn look_up_from_editor(&mut self, ctx: &egui::Context) {
        let Some(editor) = &self.editor else { return };
        let paths = editor.targets().to_vec();
        if paths.len() > 1 {
            // Each comic gets its own match, which one shared form can't show.
            self.editor = None;
            return self.open_lookup(ctx, paths);
        }

        let path = paths[0].clone();
        let record = self.comics.iter().find(|c| c.path == path);
        let file_name = record.map(ComicRecord::file_name).unwrap_or_default();
        if self.kind_of(&path) == LibraryKind::Manga {
            let mut lookup = record.map(MangaLookup::for_comic).unwrap_or_default();
            if !editor.value("Series").is_empty() {
                lookup.series = editor.value("Series").to_owned();
            }
            if !editor.value("Volume").is_empty() {
                lookup.volume = editor.value("Volume").parse().ok();
            }
            if !editor.value("Number").is_empty() {
                lookup.chapter = editor.value("Number").to_owned();
            }
            lookup.year = editor.value("Year").parse().ok().or(lookup.year);
            let target = AniListTarget { path, file_name, lookup };
            self.anilist_dialog = Some(AniListDialog::new(vec![target], "Use These Values", ctx));
            self.lookup_fills_editor = true;
            return;
        }

        let mut lookup = record.map(Lookup::for_comic).unwrap_or_default();
        for (field, value) in [("Series", &mut lookup.series), ("Number", &mut lookup.number)] {
            if !editor.value(field).is_empty() {
                *value = editor.value(field).to_owned();
            }
        }
        lookup.year = editor.value("Year").parse().ok().or(lookup.year);

        let Some(api_key) = self.comicvine_api_key() else { return };
        let target = ComicVineTarget { path, file_name, lookup };
        let ignored = self.settings.comicvine_ignored_publishers.clone();
        self.comicvine_dialog = Some(ComicVineDialog::new(vec![target], api_key, ignored, "Use These Values", ctx));
        self.lookup_fills_editor = true;
    }

    /// Fills in the fields Metron has and ComicVine doesn't (age rating,
    /// imprint and so on) where they're empty, in the background. Comics are
    /// matched by the ComicVine (or Metron) ID they were tagged with.
    fn add_metron_details(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if self.job_running() || paths.is_empty() {
            return;
        }
        let Some((user, password)) = self.settings.metron_login() else {
            let message = "Enter your Metron username and password to add details from Metron.".to_owned();
            self.settings_dialog = Some(SettingsDialog::new(self.settings.clone(), Some(message)));
            return;
        };
        let comics: Vec<PathBuf> = paths.into_iter().filter(|p| self.kind_of(p) == LibraryKind::Comic).collect();
        if comics.is_empty() {
            return self.notify(ToastKind::Info, "Metron only has comics, not manga");
        }
        let targets: Vec<PathBuf> = self.writable_comics(&comics).into_iter().map(|c| c.path).collect();
        if targets.is_empty() {
            return;
        }

        let client = RefCell::new(metron::Client::new(&user, &password));
        let series_cache: RefCell<HashMap<u64, metron::Series>> = RefCell::default();
        // Once Metron can't be used, the rest fail straight away.
        let stopped: RefCell<Option<String>> = RefCell::default();
        let work = move |path: &Path| {
            if let Some(error) = stopped.borrow().as_ref() {
                anyhow::bail!("{error}");
            }
            let result = add_metron_details_to(&mut client.borrow_mut(), &mut series_cache.borrow_mut(), path);
            if let Err(e) = &result
                && metron_check::stops_lookups(&format!("{e:#}"))
            {
                *stopped.borrow_mut() = Some(format!("{e:#}"));
            }
            result
        };
        self.start_job(ctx, JobKind::MetronDetails, targets, work);
    }

    /// The API key, or `None` after asking the user to enter one.
    fn comicvine_api_key(&mut self) -> Option<String> {
        if self.settings.comicvine_api_key.is_empty() {
            let message = "Enter your ComicVine API key to look up comics.".to_owned();
            self.settings_dialog = Some(SettingsDialog::new(self.settings.clone(), Some(message)));
            return None;
        }
        Some(self.settings.comicvine_api_key.clone())
    }

    fn show_lookup_dialogs(&mut self, ctx: &egui::Context) {
        let outcome = if let Some(dialog) = &mut self.comicvine_dialog {
            let outcome = dialog.show(ctx);
            // Saved straight away: ignoring a publisher isn't undone by Cancel.
            if let Some(ignored) = dialog.take_ignored_publishers() {
                self.settings.comicvine_ignored_publishers = ignored;
                let saved = self.settings.save();
                self.report_error(saved);
            }
            outcome
        } else if let Some(dialog) = &mut self.anilist_dialog {
            dialog.show(ctx)
        } else {
            return;
        };
        match outcome {
            Some(ScrapeOutcome::Apply(edits)) => {
                self.comicvine_dialog = None;
                self.anilist_dialog = None;
                match (&mut self.editor, edits.first()) {
                    (Some(editor), Some((_, values))) if self.lookup_fills_editor => editor.fill(values),
                    _ => self.save_info(ctx, edits),
                }
            }
            Some(ScrapeOutcome::Cancel) => {
                self.comicvine_dialog = None;
                self.anilist_dialog = None;
            }
            None => {}
        }
    }

    fn show_settings_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.settings_dialog else { return };
        match dialog.show(ctx) {
            Some(SettingsOutcome::Save(settings)) => {
                self.settings_dialog = None;
                if settings.default_view != self.settings.default_view {
                    self.view_mode = settings.default_view;
                }
                let recent_changed = settings.recent_days != self.settings.recent_days;
                self.settings = settings;
                if let Some(pull_list) = &mut self.pull_list {
                    pull_list.set_logins(self.settings.pull_logins());
                }
                if let Some(series_check) = &mut self.series_check {
                    series_check.set_metron_login(self.settings.metron_login());
                }
                let saved = self.settings.save();
                self.report_error(saved);
                if recent_changed {
                    let reloaded = self.reload();
                    self.report_error(reloaded);
                }
            }
            Some(SettingsOutcome::Cancel) => self.settings_dialog = None,
            None => {}
        }
    }

    // ----- conversion and compression -----

    fn convert_to_cbz(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if self.job_running() {
            return;
        }
        let targets: Vec<PathBuf> = self
            .comics
            .iter()
            .filter(|c| c.needs_cbz_conversion() && paths.contains(&c.path))
            .map(|c| c.path.clone())
            .collect();
        if targets.is_empty() {
            self.notify(ToastKind::Info, "Selected comics are already CBZ");
            return;
        }
        let work = |path: &Path| ComicRecord::load(&convert::convert_to_cbz(path)?);
        self.start_job(ctx, JobKind::ConvertToCbz, targets, work);
    }

    fn open_compress_dialog(&mut self, paths: Vec<PathBuf>) {
        if self.job_running() || paths.is_empty() {
            return;
        }

        // Compressing again would change nothing: AVIF pages are never re-encoded.
        let (already, targets): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|path| {
            self.comics.iter().any(|c| c.path == *path && c.compressed)
        });
        if targets.is_empty() {
            let message = match already.len() {
                1 => format!("Already compressed. {ALREADY_COMPRESSED}"),
                n => format!("All {n} comics are already compressed. {ALREADY_COMPRESSED}"),
            };
            self.notify(ToastKind::Info, message);
            return;
        }

        if let Err(e) = convert::check_avifenc() {
            return self.report_error(Err(e));
        }
        self.compress_dialog = Some(CompressDialog::new(targets, already.len(), self.compress_options));
    }

    fn show_compress_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.compress_dialog else { return };
        match dialog.show(ctx) {
            Some(CompressOutcome::Start { targets, options }) => {
                self.compress_dialog = None;
                self.compress_options = options;
                let work = move |path: &Path| ComicRecord::load(&convert::compress_avif(path, options)?);
                self.start_job(ctx, JobKind::CompressAvif, targets, work);
            }
            Some(CompressOutcome::Cancel) => self.compress_dialog = None,
            None => {}
        }
    }

    // ----- pages and archive health -----

    /// Opens the page editor, which marks pages that look like bad pages,
    /// and removes them too if `remove_bad`.
    fn open_page_editor(&mut self, ctx: &egui::Context, path: &Path, remove_bad: bool) {
        if self.job_running() {
            return;
        }
        let editor = self.db.bad_pages().and_then(|known| PageEditor::open(path, ctx, known, remove_bad));
        match editor {
            Ok(editor) => self.page_editor = Some(editor),
            Err(e) => self.report_error(Err(e)),
        }
    }

    fn show_page_editor(&mut self, ctx: &egui::Context) {
        let Some(editor) = &mut self.page_editor else { return };
        match editor.show(ctx) {
            Some(PageEditorOutcome::Save { path, pages }) => {
                self.page_editor = None;
                if self.job_running() {
                    return;
                }
                let rewrite = Rewrite { pages: Some(pages), remove_junk: false };
                let work = move |path: &Path| ComicRecord::load(&convert::rewrite_cbz(path, &rewrite)?);
                self.start_job(ctx, JobKind::EditPages, vec![path], work);
            }
            Some(PageEditorOutcome::Cancel) => self.page_editor = None,
            Some(PageEditorOutcome::MarkBad { pages, errors }) => {
                match self.add_bad_pages(pages) {
                    Ok(0) => {}
                    Ok(1) => self.notify(ToastKind::Success, "Added a page to the bad page list"),
                    Ok(n) => self.notify(ToastKind::Success, format!("Added {n} pages to the bad page list")),
                    Err(e) => self.report_error(Err(e)),
                }
                if !errors.is_empty() {
                    self.notify(ToastKind::Warning, format!("Couldn't add to the bad page list: {}", errors.join("; ")));
                }
                self.bad_pages_changed(ctx);
            }
            None => {}
        }
    }

    // ----- bad pages -----

    /// Adds pages to the bad page list, apart from ones that look like a
    /// page already on it. Returns how many were added.
    fn add_bad_pages(&mut self, pages: Vec<NewBadPage>) -> Result<usize> {
        let mut added = 0;
        for page in pages {
            if bad_pages::best_match(&self.db.bad_pages()?, &page.fingerprint).is_none() {
                self.db.add_bad_page(&page)?;
                added += 1;
            }
        }
        Ok(added)
    }

    /// Shows the bad page list as it now is wherever it's used.
    fn bad_pages_changed(&mut self, ctx: &egui::Context) {
        match self.db.bad_pages() {
            Ok(known) => {
                if let Some(editor) = &mut self.page_editor {
                    editor.set_known(known.clone());
                }
                if let Some(dialog) = &mut self.bad_pages {
                    dialog.set_known(known, ctx);
                }
            }
            Err(e) => self.report_error(Err(e)),
        }
    }

    /// Looks for bad pages in the comics in `folder` (and its subfolders),
    /// or the whole library.
    fn open_bad_pages(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        let known = match self.db.bad_pages() {
            Ok(known) => known,
            Err(e) => return self.report_error(Err(e)),
        };
        let comics = self.comics_under(folder.as_deref()).into_iter().map(|c| (c.path, c.format)).collect();
        self.bad_pages = Some(BadPagesDialog::new(scope_label(folder.as_deref()), comics, known, self.db_path.clone(), ctx));
    }

    fn show_bad_pages(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.bad_pages else { return };
        match dialog.show(ctx) {
            Some(BadPagesOutcome::Show(path)) => self.show_comic(&path),
            Some(BadPagesOutcome::EditPages(path)) => self.open_page_editor(ctx, &path, true),
            Some(BadPagesOutcome::Remove(removals)) => {
                if self.job_running() {
                    return;
                }
                let paths: Vec<PathBuf> = removals.iter().map(|(path, _)| path.clone()).collect();
                let kept: HashMap<PathBuf, Vec<String>> = removals.into_iter().collect();
                let work = move |path: &Path| {
                    let pages = kept.get(path).cloned();
                    ComicRecord::load(&convert::rewrite_cbz(path, &Rewrite { pages, remove_junk: false })?)
                };
                self.start_job(ctx, JobKind::RemoveBadPages, paths, work);
            }
            Some(BadPagesOutcome::Forget(id)) => {
                let forgotten = self.db.remove_bad_page(id);
                self.report_error(forgotten);
                self.bad_pages_changed(ctx);
            }
            Some(BadPagesOutcome::Close) => self.bad_pages = None,
            None => {}
        }
    }

    // ----- pull list -----

    /// Shows the pull list in place of the comics.
    fn open_pull_list(&mut self, ctx: &egui::Context) {
        if let Some(view) = &mut self.pull_list {
            view.check_if_stale(ctx);
            self.pull_list_open = true;
            return;
        }
        let view = PullListView::new(
            &self.db,
            self.db_path.clone(),
            self.comics.clone(),
            &self.roots,
            self.settings.pull_logins(),
            ctx,
        );
        match view {
            Ok(view) => {
                self.pull_list = Some(view);
                self.pull_list_open = true;
            }
            Err(e) => self.report_error(Err(e)),
        }
    }

    /// Takes in what a pull list check found, shown or not.
    fn poll_pull_list(&mut self) {
        if let Some(view) = &mut self.pull_list
            && view.poll(&self.db)
        {
            let counted = self.update_pull_count();
            self.report_error(counted);
        }
    }

    fn show_pull_list(&mut self, ui: &mut egui::Ui) {
        let Some(view) = &mut self.pull_list else { return };
        match view.show(ui, &self.db, &mut self.thumbnails) {
            Some(PullListOutcome::Changed) => {
                let counted = self.update_pull_count();
                self.report_error(counted);
            }
            Some(PullListOutcome::OpenSettings) => {
                let message = "Enter your ComicVine API key to check the pull list.".to_owned();
                self.settings_dialog = Some(SettingsDialog::new(self.settings.clone(), Some(message)));
            }
            Some(PullListOutcome::Show(path)) => self.show_comic(&path),
            None => {}
        }
    }

    /// Checks the archives in `folder` (and its subfolders), or the whole library.
    fn open_health(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        let comics = self.comics_under(folder.as_deref()).into_iter().map(|c| (c.path, c.format)).collect();
        self.health = Some(HealthDialog::new(scope_label(folder.as_deref()), comics, ctx));
    }

    fn show_health(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.health else { return };
        match dialog.show(ctx) {
            Some(HealthOutcome::Show(path)) => self.show_comic(&path),
            Some(HealthOutcome::EditPages(path)) => self.open_page_editor(ctx, &path, false),
            Some(HealthOutcome::Fix(paths)) => {
                if self.job_running() {
                    return;
                }
                let rewrite = Rewrite { pages: None, remove_junk: true };
                let work = move |path: &Path| ComicRecord::load(&convert::rewrite_cbz(path, &rewrite)?);
                self.start_job(ctx, JobKind::FixArchives, paths, work);
            }
            Some(HealthOutcome::Close) => self.health = None,
            None => {}
        }
    }

    // ----- background jobs -----

    /// True (with a status message) if a job is already running.
    fn job_running(&mut self) -> bool {
        if self.job.is_some() {
            self.notify(ToastKind::Info, "Wait for the current job to finish");
        }
        self.job.is_some()
    }

    fn start_job<W>(&mut self, ctx: &egui::Context, kind: JobKind, paths: Vec<PathBuf>, work: W)
    where
        W: Fn(&Path) -> Result<ComicRecord> + Send + 'static,
    {
        let ctx = ctx.clone();
        let total = paths.len();
        let handle = jobs::spawn(kind, self.db_path.clone(), paths, work, move || ctx.request_repaint());
        self.job = Some(JobProgress { handle, done: 0, total, current: String::new() });
    }

    fn modal_open(&self) -> bool {
        self.editor.is_some()
            || self.page_editor.is_some()
            || self.compress_dialog.is_some()
            || self.comicvine_dialog.is_some()
            || self.anilist_dialog.is_some()
            || self.settings_dialog.is_some()
            || self.about.is_some()
            || self.add_folder.is_some()
            || self.story_arcs.is_some()
            || self.show_errors
            || self.confirm_quit
    }

    fn show_errors_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.errors.as_ref().filter(|_| self.show_errors) else { return };
        if dialog.show(ctx) {
            // Seen; nothing left to offer until the next scan or job.
            self.errors = None;
            self.show_errors = false;
        }
    }

    /// Asks before quitting mid-job, so a comic isn't left half-rewritten.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && self.job.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_quit = !self.quit_when_idle;
        }
        if self.quit_when_idle && self.job.is_none() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        let Some(job) = self.job.as_ref().filter(|_| self.confirm_quit) else {
            self.confirm_quit = false;
            return;
        };
        match show_quit_dialog(ctx, job.handle.kind.title()) {
            Some(QuitOutcome::StopAndQuit) => {
                job.handle.cancel();
                self.quit_when_idle = true;
                self.confirm_quit = false;
            }
            Some(QuitOutcome::KeepRunning) => self.confirm_quit = false,
            None => {}
        }
    }

    fn show_editor(&mut self, ctx: &egui::Context) {
        // Hidden while a dialog it opened (ComicVine, AniList, or Settings to
        // enter an API key) is on top, so the two don't both react to keys
        // like Escape.
        if self.comicvine_dialog.is_some() || self.anilist_dialog.is_some() || self.settings_dialog.is_some() {
            return;
        }
        let Some(editor) = &mut self.editor else { return };
        match editor.show(ctx) {
            Some(EditorOutcome::Save { targets, changes }) => {
                self.editor = None;
                let edits = targets.into_iter().map(|path| (path, changes.clone())).collect();
                self.save_info(ctx, edits);
            }
            Some(EditorOutcome::LookUp) => self.look_up_from_editor(ctx),
            Some(EditorOutcome::Cancel) => self.editor = None,
            None => {}
        }
    }

    // ----- series check -----

    /// Checks the comics in `folder` (and its subfolders), or the whole library.
    fn open_series_check(&mut self, ctx: &egui::Context, folder: Option<PathBuf>) {
        let entered = match self.db.all_collects() {
            Ok(entered) => entered,
            Err(e) => return self.report_error(Err(e)),
        };
        let metron = match self.metron_facts() {
            Ok(metron) => metron,
            Err(e) => return self.report_error(Err(e)),
        };
        let access = MetronAccess {
            login: self.settings.metron_login(),
            db_path: self.db_path.clone(),
            followed: self.followed_metron_series(),
        };
        let comics = self.comics_under(folder.as_deref());
        self.series_check = Some(SeriesCheckDialog::new(scope_label(folder.as_deref()), comics, entered, metron, access, ctx));
    }

    /// What's been looked up on Metron for the Series Check.
    fn metron_facts(&self) -> Result<MetronFacts> {
        Ok(MetronFacts { collects: self.db.metron_collects()?, ends: self.db.metron_series_ends()? })
    }

    /// The Metron series the pull list found, by normalised series name.
    fn followed_metron_series(&self) -> HashMap<String, u64> {
        let follows = self.db.follows().unwrap_or_default();
        follows
            .into_iter()
            .filter_map(|f| Some((series_check::normalize_series(&f.key.series), f.metron.id.filter(|&id| id != 0)?)))
            .collect()
    }

    /// Opens Library Stats for `folder` (and its subfolders), or the whole library.
    fn open_stats(&mut self, folder: Option<PathBuf>) {
        let original_sizes = match self.db.original_sizes() {
            Ok(sizes) => sizes,
            Err(e) => return self.report_error(Err(e)),
        };
        let comics = self.comics_under(folder.as_deref());
        let stats = stats::compute(&comics, &original_sizes, self.recent_since);
        self.stats = Some(StatsDialog::new(scope_label(folder.as_deref()), stats, self.settings.recent_days));
    }

    fn open_story_arcs(&mut self, folder: &Path) {
        if self.job_running() {
            return;
        }
        let comics = self.comics_under(Some(folder));
        self.story_arcs = Some(StoryArcsDialog::new(scope_label(Some(folder)), &comics));
    }

    fn show_story_arcs(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.story_arcs else { return };
        match dialog.show(ctx) {
            Some(ArcsOutcome::Apply(edits)) => {
                self.story_arcs = None;
                self.save_info(ctx, edits);
            }
            Some(ArcsOutcome::Cancel) => self.story_arcs = None,
            None => {}
        }
    }

    fn comics_under(&self, folder: Option<&Path>) -> Vec<ComicRecord> {
        self.comics
            .iter()
            .filter(|c| folder.is_none_or(|f| c.path.starts_with(f)))
            .cloned()
            .collect()
    }

    fn show_series_check(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.series_check else { return };
        match dialog.show(ctx) {
            Some(SeriesCheckOutcome::SetCollects(path, issues)) => {
                let saved = self.db.set_collects(&path, &issues);
                if saved.is_ok() {
                    dialog.set_entered(path, issues);
                }
                self.report_error(saved);
            }
            Some(SeriesCheckOutcome::Show(path)) => self.show_comic(&path),
            Some(SeriesCheckOutcome::Close) => self.series_check = None,
            None => {}
        }
    }

    /// Selects a comic in the library and scrolls to it, showing its folder.
    fn show_comic(&mut self, path: &Path) {
        self.pull_list_open = false;
        let Some(comic) = self.comics.iter().find(|c| c.path == path) else {
            return self.notify(ToastKind::Info, "That comic is no longer in the library");
        };
        self.filter.scope = Scope::Folder(comic.folder().to_path_buf());
        self.table.sort_for_scope(&self.filter.scope);
        self.filter.search.clear();
        // The folder filter could hide the folder being revealed.
        self.tree_filter.clear();
        self.tree_reveal = Some(comic.folder().to_path_buf());
        self.refresh_visible();
        if let Some(position) = self.visible.iter().position(|&i| self.comics[i].path == path) {
            self.selection.select_only(position, path);
            self.scroll_to = Some(path.to_path_buf());
        }
    }

    // ----- library management -----

    fn add_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().set_title("Add Library Folder").pick_folder() {
            self.add_folder = Some(AddFolderDialog::new(folder));
        }
    }

    fn show_add_folder_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.add_folder else { return };
        match dialog.show(ctx) {
            Some(AddFolderOutcome::Add(folder, kind)) => {
                self.add_folder = None;
                self.report_error(self.db.add_root(&folder, kind));
                let reloaded = self.reload();
                self.report_error(reloaded);
                self.start_scan(ctx);
            }
            Some(AddFolderOutcome::Cancel) => self.add_folder = None,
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

    fn remove_root(&mut self, root: &Path) {
        self.report_error(self.db.remove_root(root));
        if self.filter.scope.folder().is_some_and(|f| f.starts_with(root)) {
            self.filter.scope = Scope::All;
        }
        let reloaded = self.reload();
        self.report_error(reloaded);
    }

    /// Replaces the list offered by the status bar's problems link.
    fn set_errors(&mut self, title: &str, errors: Vec<(PathBuf, String)>) {
        self.show_errors = false;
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
            TreeAction::Follow { series, follow } => self.set_following(ctx, &series, follow),
            TreeAction::StoryArcs(folder) => self.open_story_arcs(&folder),
            TreeAction::RemoveRoot(root) => self.remove_root(&root),
            TreeAction::SetKind(root, kind) => self.set_root_kind(&root, kind),
            TreeAction::OpenInFileManager(dir) => self.open_dir(&dir),
        }
    }

    fn handle_comic_action(&mut self, action: ComicAction, ctx: &egui::Context) {
        match action {
            ComicAction::EditInfo(paths) => self.open_editor(paths),
            ComicAction::ConvertToCbz(paths) => self.convert_to_cbz(ctx, paths),
            ComicAction::CompressAvif(paths) => self.open_compress_dialog(paths),
            ComicAction::EditPages(path) => self.open_page_editor(ctx, &path, false),
            ComicAction::LookUp(paths) => self.open_lookup(ctx, paths),
            ComicAction::AddMetronDetails(paths) => self.add_metron_details(ctx, paths),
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
                    self.about = Some(AboutDialog::new(self.db_path.clone()));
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
        let can_scan = self.scan.is_none() && !self.roots.is_empty();
        if ui.add_enabled(can_scan, icons::button("view-refresh", "", "Refresh Library")).clicked() {
            ui.close();
            self.start_scan(ui.ctx());
        }
        ui.separator();
        if ui.add(icons::button("configure", "", "Settings…")).clicked() {
            ui.close();
            self.settings_dialog = Some(SettingsDialog::new(self.settings.clone(), None));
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
        } else if self.job.is_some() {
            "Wait for the current job to finish"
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
            .add_enabled(enabled, icons::button("globe", "", "Add Details from Metron"))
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
        let in_library = !self.pull_list_open && !self.roots.is_empty();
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
            let saved = self.settings.save();
            self.report_error(saved);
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
        if ui.add_enabled(can_check, icons::button("edit-find", "", "Find Bad Pages…")).clicked() {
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
            let disabled_reason = if self.job.is_some() {
                Some("Wait for the current job to finish")
            } else if self.selection.is_empty() {
                Some("Select comics first")
            } else {
                None
            };
            type MakeAction = fn(Vec<PathBuf>) -> ComicAction;
            let actions: [(&str, &str, &str, MakeAction); 4] = [
                ("document-edit", "Edit Info", "Edit the selected comics' info (Ctrl+I)", ComicAction::EditInfo),
                ("globe", "Look Up", "Look up the selected comics on ComicVine, or manga on AniList", ComicAction::LookUp),
                ("convert", "Convert", "Convert the selected comics to CBZ", ComicAction::ConvertToCbz),
                ("archive-insert", "Compress", "Compress the selected comics' pages to AVIF", ComicAction::CompressAvif),
            ];
            for (i, (icon, label, tooltip, make)) in actions.into_iter().enumerate() {
                if i == 2 {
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
            self.refresh_visible();
        }
    }

    fn details_toggle(&mut self, ui: &mut egui::Ui) {
        let shown = self.settings.show_details;
        let tone = if shown { Tone::Selected } else { Tone::Normal };
        let button = icons::button_toned("documentinfo", "ℹ", "Details", tone).selected(shown).frame_when_inactive(true);
        if ui.add(button).on_hover_text("Show or hide the details pane").clicked() {
            self.settings.show_details = !shown;
            let saved = self.settings.save();
            self.report_error(saved);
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
            let selected = self.selection.len();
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
                    progress_bar(ui, 200.0, fraction(job.done, job.total), &text);
                    let cancel_text =
                        if self.quit_when_idle { "Quitting after current comic…" } else { "Cancelling after current comic…" };
                    ui.label(if cancelling { cancel_text } else { &job.current });
                } else if let Some(scan) = &self.scan {
                    if scan.total == 0 {
                        // Still finding the comics; there's nothing to count yet.
                        ui.spinner();
                    } else {
                        progress_bar(ui, 200.0, fraction(scan.done, scan.total), &format!("{}/{}", scan.done, scan.total));
                    }
                }
                if let Some(errors) = &self.errors {
                    let icon = icons::image("dialog-warning");
                    let text = match errors.count() {
                        1 => "1 problem".to_owned(),
                        n => format!("{n} problems"),
                    };
                    let text = if icon.is_some() { text } else { format!("⚠ {text}") };
                    if ui.link(text).on_hover_text("Show details").clicked() {
                        self.show_errors = true;
                    }
                    if let Some(icon) = icon {
                        ui.add(icon);
                    }
                }
                ui.label(&self.status);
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

    /// Draws the list or grid of comics.
    fn comic_view(&mut self, ui: &mut egui::Ui) -> Option<ComicAction> {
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
        };
        match self.view_mode {
            ViewMode::Grid => self.grid.show(ui, &mut view, &mut self.thumbnails, scroll_to),
            ViewMode::List => {
                let response = self.table.show(ui, &mut view, scroll_to);
                if response.sort_changed {
                    self.table.sort(&self.comics, &mut self.visible);
                }
                if response.columns_changed {
                    self.settings.hidden_columns = self.table.hidden_columns();
                    let saved = self.settings.save();
                    self.report_error(saved);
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
        self.poll_scan();
        self.poll_job();
        self.poll_pull_list();
        self.thumbnails.begin_frame(&ctx);
        if !self.modal_open() && ctx.input(|i| i.key_pressed(egui::Key::F5)) {
            self.refresh(&ctx, self.filter.scope.folder().map(Path::to_path_buf));
        }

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
        let mut actions = Vec::new();
        if !self.roots.is_empty() && !pull_list {
            let toolbar = egui::Panel::top("toolbar").frame(bar(egui::Margin::symmetric(10, 8)));
            actions.extend(toolbar.show(ui, |ui| self.toolbar(ui)).inner);
        }

        if self.settings.show_details && !self.roots.is_empty() && !pull_list {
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
            actions.extend(self.comic_view(ui));
        });
        // The panes sit behind any open dialog; ignore them meanwhile.
        if !self.modal_open() {
            for action in actions {
                self.handle_comic_action(action, &ctx);
            }
        }

        self.show_editor(&ctx);
        self.show_compress_dialog(&ctx);
        self.show_lookup_dialogs(&ctx);
        self.show_settings_dialog(&ctx);
        self.show_errors_dialog(&ctx);
        self.show_series_check(&ctx);
        self.show_health(&ctx);
        self.show_bad_pages(&ctx);
        self.show_page_editor(&ctx);
        if let Some(stats) = &mut self.stats && !stats.show(&ctx) {
            self.stats = None;
        }
        if let Some(about) = &mut self.about && about.show(&ctx) {
            self.about = None;
        }
        self.show_add_folder_dialog(&ctx);
        self.show_story_arcs(&ctx);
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
    text
}

/// Unreadable comics, then missing library folders.
fn scan_errors(report: ScanReport) -> Vec<(PathBuf, String)> {
    let missing = "Library folder not found or not readable. Its comics stay in the library until it's back.";
    let mut errors = report.errors;
    errors.extend(report.unavailable.into_iter().map(|root| (root, missing.to_owned())));
    errors
}

/// Fills in a comic's empty fields from Metron. `series` keeps the series
/// already fetched, as many comics are often in the same one.
fn add_metron_details_to(
    client: &mut metron::Client,
    series: &mut HashMap<u64, metron::Series>,
    path: &Path,
) -> Result<ComicRecord> {
    let mut info = archive::read_comic_info(path)?;
    let id = match metron_check::find_issue(client, &info)? {
        Found::Issue { id, .. } => id,
        Found::NotOnMetron => anyhow::bail!("Metron hasn't got this issue"),
        Found::Untagged => anyhow::bail!("not matched to an issue yet: look it up on ComicVine first"),
    };
    let detail = client.issue(id)?;
    // The series is only needed for its issue count.
    let in_series = if info.get("Count").is_none() {
        match series.entry(detail.series.id) {
            std::collections::hash_map::Entry::Occupied(found) => Some(found.into_mut()),
            std::collections::hash_map::Entry::Vacant(slot) => Some(slot.insert(client.series(detail.series.id)?)),
        }
    } else {
        None
    };
    let empty = |info: &crate::comicinfo::ComicInfo, name: &str| info.get(name).is_none_or(|v| v == "Unknown");
    let mut changed = false;
    for (name, value) in metron::comicinfo_values(&detail, in_series.as_deref()) {
        if empty(&info, name) {
            info.set(name, &value);
            changed = true;
        }
    }
    if changed {
        archive::write_comic_info(path, &info)?;
    }
    ComicRecord::load(path)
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


