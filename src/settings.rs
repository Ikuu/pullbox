//! User settings, stored as JSON in the config directory
//! (e.g. `~/.config/pullbox/settings.json`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::convert::CompressOptions;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub comicvine_api_key: String,
    /// Publishers whose series ComicVine lookups hide, e.g. foreign-language
    /// reprints.
    pub comicvine_ignored_publishers: Vec<String>,
    /// An optional Metron account, for the pull list's series status and
    /// announced issues.
    pub metron_username: String,
    pub metron_password: String,
    /// An optional Suwayomi server, for new chapters of followed manga.
    pub suwayomi_url: String,
    pub suwayomi_username: String,
    pub suwayomi_password: String,
    /// The view the comic pane opens in.
    pub default_view: ViewMode,
    /// How far back "Recently Added" looks.
    pub recent_days: u32,
    /// Whether the details pane is open.
    pub show_details: bool,
    /// Titles of the list columns the user has hidden.
    pub hidden_columns: Vec<String>,
    /// What Tidy Up does.
    pub tidy: TidySteps,
}

/// The steps Tidy Up takes, in this order. Each can be turned off in Settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TidySteps {
    pub convert_to_cbz: bool,
    /// ComicVine for comics, AniList for manga.
    pub look_up: bool,
    pub metron: bool,
    /// Show each comic's details to check and edit by hand.
    pub details: bool,
    pub bad_pages: bool,
    pub compress: bool,
    pub compress_options: CompressOptions,
}

impl Default for TidySteps {
    fn default() -> Self {
        Self {
            convert_to_cbz: true,
            look_up: true,
            metron: true,
            details: true,
            bad_pages: true,
            compress: true,
            compress_options: CompressOptions::default(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            comicvine_api_key: String::new(),
            comicvine_ignored_publishers: Vec::new(),
            metron_username: String::new(),
            metron_password: String::new(),
            suwayomi_url: String::new(),
            suwayomi_username: String::new(),
            suwayomi_password: String::new(),
            default_view: ViewMode::default(),
            recent_days: 30,
            show_details: true,
            hidden_columns: Vec::new(),
            tidy: TidySteps::default(),
        }
    }
}

/// How the comic pane shows comics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    #[default]
    List,
    Grid,
}

impl ViewMode {
    pub fn label(self) -> &'static str {
        match self {
            ViewMode::List => "List",
            ViewMode::Grid => "Covers",
        }
    }
}

impl Settings {
    /// The Metron username and password, if both are set.
    pub fn metron_login(&self) -> Option<(String, String)> {
        let username = self.metron_username.trim();
        (!username.is_empty() && !self.metron_password.is_empty()).then(|| (username.to_owned(), self.metron_password.clone()))
    }

    /// The Suwayomi server and its login, if an address is set.
    pub fn suwayomi_login(&self) -> Option<crate::suwayomi::Login> {
        let url = self.suwayomi_url.trim();
        (!url.is_empty()).then(|| crate::suwayomi::Login {
            url: url.to_owned(),
            username: self.suwayomi_username.trim().to_owned(),
            password: self.suwayomi_password.clone(),
        })
    }

    /// What a pull list check can use.
    pub fn pull_logins(&self) -> crate::library::pull_check::Logins {
        crate::library::pull_check::Logins {
            comicvine_key: self.comicvine_api_key.clone(),
            ignored_publishers: self.comicvine_ignored_publishers.clone(),
            metron: self.metron_login(),
            suwayomi: self.suwayomi_login(),
        }
    }

    /// Loads settings, falling back to defaults if the file is missing or invalid.
    pub fn load() -> Self {
        let Some(path) = settings_path() else { return Self::default() };
        match fs::read_to_string(&path) {
            Ok(json) => serde_json::from_str(&json).unwrap_or_else(|e| {
                eprintln!("ignoring invalid settings file {}: {e}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = settings_path().context("no config directory available")?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        write_private(&path, serde_json::to_string_pretty(self)?.as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))
    }
}

/// Writes `contents` to a file only the current user can read: it holds the
/// ComicVine API key and Metron password.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        // `mode` only applies to new files; tighten one saved by older builds.
        if path.exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    options.open(path)?.write_all(contents)
}

/// Where the settings are saved (e.g. `~/.config/pullbox/settings.json`).
pub fn settings_path() -> Option<PathBuf> {
    crate::util::project_dirs().map(|dirs| dirs.config_dir().join("settings.json"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn settings_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // As saved by older builds.
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        write_private(&path, b"{\"comicvine_api_key\": \"secret\"}").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(fs::read_to_string(&path).unwrap().contains("secret"));
    }
}
