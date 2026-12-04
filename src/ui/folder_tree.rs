//! Left-hand library tree: root folders and the subfolders that contain comics.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use egui::collapsing_header::CollapsingState;

use super::widgets;
use crate::icons::{self, Tone};
use crate::library::{ComicRecord, LibraryKind, Root};
use crate::util::natural_cmp;

/// The part of the library the comic pane shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    /// Comics added in the last few days.
    Recent,
    /// A folder, with or without its subfolders.
    Folder(PathBuf),
}

impl Scope {
    pub fn folder(&self) -> Option<&Path> {
        match self {
            Scope::Folder(folder) => Some(folder),
            _ => None,
        }
    }
}

pub enum TreeAction {
    Select(Scope),
    /// Re-read a folder from disk; `None` refreshes the whole library.
    Refresh(Option<PathBuf>),
    /// Look for missing issues and duplicates in a folder, or the whole library.
    CheckSeries(Option<PathBuf>),
    /// Show sizes, savings and tagging for a folder, or the whole library.
    Stats(Option<PathBuf>),
    /// Look for damaged archives, bad pages and junk in a folder, or the whole library.
    CheckArchives(Option<PathBuf>),
    /// Organise the manga in a folder into story arcs.
    StoryArcs(PathBuf),
    RemoveRoot(PathBuf),
    /// Open the pull list of followed series.
    PullList,
    /// Change what a library folder holds.
    SetKind(PathBuf, LibraryKind),
    OpenInFileManager(PathBuf),
}

#[derive(Default)]
pub struct FolderTree {
    roots: Vec<FolderNode>,
    total: usize,
    /// Comics added since the "Recently Added" cutoff.
    recent: usize,
    /// New issues on the pull list.
    pull_new: usize,
}

struct FolderNode {
    path: PathBuf,
    name: String,
    /// Comics in this folder and all of its subfolders.
    comic_count: usize,
    /// What the folder holds, for library folders.
    kind: Option<LibraryKind>,
    children: Vec<FolderNode>,
}

impl FolderTree {
    /// `recent_since` is the "Recently Added" cutoff, in seconds since the Unix epoch.
    pub fn build(roots: &[Root], comics: &[ComicRecord], recent_since: i64) -> Self {
        let mut direct_counts: BTreeMap<&Path, usize> = BTreeMap::new();
        for comic in comics {
            *direct_counts.entry(comic.folder()).or_default() += 1;
        }

        let roots = roots
            .iter()
            .map(|root| {
                // Every folder between the root and a folder holding comics.
                let mut folders = BTreeSet::new();
                for dir in direct_counts.keys().filter(|d| d.starts_with(&root.path)) {
                    for ancestor in dir.ancestors().take_while(|a| a.starts_with(&root.path)) {
                        folders.insert(ancestor);
                    }
                }
                let mut node = build_node(&root.path, &folders, &direct_counts);
                node.name = root.path.display().to_string();
                node.kind = Some(root.kind);
                node
            })
            .collect();

        let recent = comics.iter().filter(|c| c.added >= recent_since).count();
        Self { roots, total: comics.len(), recent, pull_new: 0 }
    }

    pub fn set_pull_count(&mut self, new_issues: usize) {
        self.pull_new = new_issues;
    }

    /// Draws the tree. A non-empty `filter` shows only folders whose name
    /// contains it (case-insensitive), plus the folders leading to them.
    /// `reveal` expands the folders leading to that folder and scrolls to it.
    pub fn show(&self, ui: &mut egui::Ui, scope: &Scope, filter: &str, reveal: Option<&Path>) -> Option<TreeAction> {
        let needle = filter.trim().to_lowercase();
        let filter = if needle.is_empty() { Filter::Off } else { Filter::Searching(&needle) };
        let mut action = None;

        let entries = [
            (Scope::All, "document-multiple", "All Comics", self.total),
            (Scope::Recent, "clock", "Recently Added", self.recent),
        ];
        for (entry, icon, name, count) in entries {
            let is_selected = *scope == entry;
            let mut response = entry_label(ui, is_selected, icon, name, count);
            if entry == Scope::Recent {
                response = response.on_hover_text("Newest first. Change how far back it looks in Settings.");
            }
            if response.clicked() {
                action = Some(click_action(is_selected, entry));
            }
            response.context_menu(|ui| {
                if ui.add(icons::button("view-refresh", "", "Refresh Library").shortcut_text("F5")).clicked() {
                    action = Some(TreeAction::Refresh(None));
                    ui.close();
                }
                if ui.add(icons::button("view-statistics", "", "Check Series…")).clicked() {
                    action = Some(TreeAction::CheckSeries(None));
                    ui.close();
                }
                if ui.add(icons::button("checkmark", "", "Check Archives…")).clicked() {
                    action = Some(TreeAction::CheckArchives(None));
                    ui.close();
                }
                if ui.add(icons::button("office-chart-bar", "", "Library Stats…")).clicked() {
                    action = Some(TreeAction::Stats(None));
                    ui.close();
                }
            });
        }
        // Opens a window rather than showing comics, so it's never selected.
        let pull = entry_label(ui, false, "bookmarks", "Pull List", self.pull_new)
            .on_hover_text("New and upcoming issues of the series you follow, from ComicVine");
        if pull.clicked() {
            action = Some(TreeAction::PullList);
        }
        ui.separator();

        let selected = scope.folder();

        let mut any_shown = false;
        for root in &self.roots {
            any_shown |= show_node(ui, root, root.kind.unwrap_or_default(), selected, filter, reveal, &mut action);
        }
        if !any_shown && filter != Filter::Off {
            ui.weak("No matching folders");
        }
        action
    }
}

/// A tree entry: an icon, its name, then a dimmer comic count.
fn entry_label(ui: &mut egui::Ui, selected: bool, icon: &str, name: &str, count: usize) -> egui::Response {
    let visuals = ui.visuals();
    let count_color = if selected { visuals.selection.stroke.color } else { visuals.weak_text_color() };
    let count = egui::RichText::new(count.to_string()).color(count_color);
    let tone = if selected { Tone::Selected } else { Tone::Normal };
    let button = match icons::toned(icon, tone) {
        Some(icon) => widgets::selectable(selected, (icon, name, count)),
        None => widgets::selectable(selected, (name, count)),
    };
    ui.add(button.gap(6.0))
}

/// Clicking an entry selects it; clicking the already-selected entry refreshes
/// its folder (or the whole library).
fn click_action(already_selected: bool, scope: Scope) -> TreeAction {
    if already_selected { TreeAction::Refresh(scope.folder().map(Path::to_path_buf)) } else { TreeAction::Select(scope) }
}

fn build_node(path: &Path, folders: &BTreeSet<&Path>, direct_counts: &BTreeMap<&Path, usize>) -> FolderNode {
    let mut children: Vec<FolderNode> = folders
        .iter()
        .filter(|f| f.parent() == Some(path))
        .map(|child| build_node(child, folders, direct_counts))
        .collect();
    children.sort_by(|a, b| natural_cmp(&a.name, &b.name));

    let own = direct_counts.get(path).copied().unwrap_or(0);
    FolderNode {
        path: path.to_path_buf(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        comic_count: own + children.iter().map(|c| c.comic_count).sum::<usize>(),
        kind: None,
        children,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter<'a> {
    Off,
    /// Inside a folder that matched: everything is shown.
    InsideMatch,
    /// Looking for folders whose (lower-cased) name contains this.
    Searching(&'a str),
}

fn name_matches(node: &FolderNode, needle: &str) -> bool {
    node.name.to_lowercase().contains(needle)
}

fn subtree_matches(node: &FolderNode, needle: &str) -> bool {
    name_matches(node, needle) || node.children.iter().any(|c| subtree_matches(c, needle))
}

/// Draws `node` and its children. Returns false if the filter hid it.
/// `kind` is what the library folder holding `node` holds.
fn show_node(
    ui: &mut egui::Ui,
    node: &FolderNode,
    kind: LibraryKind,
    selected: Option<&Path>,
    filter: Filter,
    reveal: Option<&Path>,
    action: &mut Option<TreeAction>,
) -> bool {
    let is_root = node.kind.is_some();
    // Roots are full paths, so they're never matched by name themselves.
    let (child_filter, open_by_default) = match filter {
        Filter::Off => (Filter::Off, is_root),
        Filter::InsideMatch => (Filter::InsideMatch, false),
        Filter::Searching(needle) if !is_root && name_matches(node, needle) => (Filter::InsideMatch, false),
        // Expanded, as the path leading to a match further down.
        Filter::Searching(needle) if node.children.iter().any(|c| subtree_matches(c, needle)) => (filter, true),
        Filter::Searching(_) => return false,
    };

    let mut label = |ui: &mut egui::Ui| {
        let is_selected = selected == Some(node.path.as_path());
        let icon = match node.kind {
            Some(LibraryKind::Manga) => "folder-book",
            Some(LibraryKind::Comic) => "folder-library",
            None => "folder",
        };
        let hover = match node.kind {
            Some(kind) => format!("{}\n{} folder", node.path.display(), kind.label()),
            None => node.path.display().to_string(),
        };
        let response = entry_label(ui, is_selected, icon, &node.name, node.comic_count).on_hover_text(hover);
        if reveal == Some(node.path.as_path()) {
            response.scroll_to_me(Some(egui::Align::Center));
        }
        if response.clicked() {
            *action = Some(click_action(is_selected, Scope::Folder(node.path.clone())));
        }
        response.context_menu(|ui| {
            if ui.add(icons::button("view-refresh", "", "Refresh")).clicked() {
                *action = Some(TreeAction::Refresh(Some(node.path.clone())));
                ui.close();
            }
            if ui.add(icons::button("view-statistics", "", "Check Series…")).clicked() {
                *action = Some(TreeAction::CheckSeries(Some(node.path.clone())));
                ui.close();
            }
            if ui.add(icons::button("checkmark", "", "Check Archives…")).clicked() {
                *action = Some(TreeAction::CheckArchives(Some(node.path.clone())));
                ui.close();
            }
            if ui.add(icons::button("office-chart-bar", "", "Stats…")).clicked() {
                *action = Some(TreeAction::Stats(Some(node.path.clone())));
                ui.close();
            }
            if kind == LibraryKind::Manga && ui.add(icons::button("format-list-ordered", "", "Story Arcs…")).clicked() {
                *action = Some(TreeAction::StoryArcs(node.path.clone()));
                ui.close();
            }
            if ui.add(icons::button("folder-open", "", "Open in File Manager")).clicked() {
                *action = Some(TreeAction::OpenInFileManager(node.path.clone()));
                ui.close();
            }
            if let Some(current) = node.kind {
                ui.separator();
                ui.menu_button("Holds", |ui| {
                    for kind in LibraryKind::ALL {
                        if ui.radio(current == kind, kind.label()).clicked() {
                            if kind != current {
                                *action = Some(TreeAction::SetKind(node.path.clone(), kind));
                            }
                            ui.close();
                        }
                    }
                });
                if ui.add(icons::button("list-remove", "", "Remove from Library")).clicked() {
                    *action = Some(TreeAction::RemoveRoot(node.path.clone()));
                    ui.close();
                }
            }
        });
    };

    if node.children.is_empty() {
        ui.horizontal(|ui| {
            // Line leaves up with siblings that have an expand arrow, which
            // takes the full indent width with no gap after it.
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(ui.spacing().indent);
            label(ui);
        });
        return true;
    }

    // Separate expanded/collapsed state while filtering, so clearing the
    // filter restores the tree as it was.
    let id = ui.make_persistent_id((&node.path, filter != Filter::Off));
    let mut state = CollapsingState::load_with_default_open(ui.ctx(), id, open_by_default);
    if reveal.is_some_and(|r| r != node.path && r.starts_with(&node.path)) && !state.is_open() {
        state.set_open(true);
        // Opened at once rather than animated, so the revealed folder is
        // already in place to scroll to.
        ui.ctx().animate_bool_with_time(state.id(), true, 0.0);
    }
    state.show_header(ui, label).body(|ui| {
        for child in &node.children {
            show_node(ui, child, kind, selected, child_filter, reveal, action);
        }
    });
    true
}
