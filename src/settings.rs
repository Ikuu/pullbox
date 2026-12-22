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

    /// Loads settings, with defaults if there's no file yet, and what went
    /// wrong if they couldn't all be read.
    pub fn load() -> (Self, Option<String>) {
        settings_path().map(|path| Self::load_from(&path)).unwrap_or_default()
    }

    /// The next save replaces the file, so one that isn't valid is copied
    /// first, and whichever settings in it can be read are kept.
    fn load_from(path: &Path) -> (Self, Option<String>) {
        let json = match fs::read(path) {
            Ok(json) => json,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Default::default(),
            Err(e) => return (Self::default(), Some(format!("Couldn't read your settings: {e}"))),
        };
        let error = match serde_json::from_slice(&json) {
            Ok(settings) => return (settings, None),
            Err(e) => e,
        };
        eprintln!("invalid settings file {}: {error}", path.display());
        let backup = path.with_extension("json.bak");
        let problem = match write_private(&backup, &json) {
            Ok(()) => format!("Some settings couldn't be read and were reset. The old file is saved as {}", backup.display()),
            Err(e) => format!("Some settings couldn't be read and were reset. The old file couldn't be backed up: {e}"),
        };
        (Self::salvage(&json), Some(problem))
    }

    /// The settings in `json` that are valid, with defaults for the rest.
    fn salvage(json: &[u8]) -> Self {
        let mut settings = Self::default();
        let Ok(saved) = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(json) else { return settings };
        let mut valid = serde_json::Map::new();
        for (name, value) in saved {
            valid.insert(name.clone(), value);
            match serde_json::from_value(valid.clone().into()) {
                Ok(read) => settings = read,
                Err(_) => {
                    valid.remove(&name);
                }
            }
        }
        settings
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

/// One writer serialises saves. Dropping the sender drains the last snapshot
/// before the application exits.
pub struct Writer {
    sender: Option<std::sync::mpsc::Sender<Settings>>,
    errors: std::sync::mpsc::Receiver<anyhow::Error>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Writer {
    pub fn new(ctx: egui::Context) -> Self {
        Self::start(ctx, Settings::save)
    }

    fn start(ctx: egui::Context, save: impl Fn(&Settings) -> Result<()> + Send + 'static) -> Self {
        let (sender, rx) = std::sync::mpsc::channel::<Settings>();
        let (tx, errors) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            while let Ok(first) = rx.recv() {
                let latest = rx.try_iter().last().unwrap_or(first);
                if let Err(error) = save(&latest) {
                    eprintln!("settings: {error:#}");
                    let _ = tx.send(error);
                    ctx.request_repaint();
                }
            }
        });
        Self { sender: Some(sender), errors, thread: Some(thread) }
    }

    pub fn submit(&self, settings: &Settings) {
        if self.sender.as_ref().unwrap().send(settings.clone()).is_err() {
            eprintln!("settings writer stopped");
        }
    }

    pub fn error(&self) -> Option<anyhow::Error> {
        self.errors.try_recv().ok()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        drop(self.sender.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn flushes_last_snapshot_on_close() {
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = Writer::start(egui::Context::default(), move |s| Ok(tx.send(s.recent_days)?));
    for recent_days in 1..=50 {
        writer.submit(&Settings { recent_days, ..Default::default() });
    }
    drop(writer);
    assert_eq!(rx.iter().last(), Some(50));
}

/// Writes `contents` to a file only the current user can read: it holds the
/// ComicVine API key and Metron password.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    temp.write_all(contents)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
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
    fn keeps_what_it_can_of_an_invalid_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let backup = dir.path().join("settings.json.bak");
        assert_eq!(Settings::load_from(&path), (Settings::default(), None), "no file yet");

        // A view from some other version, beside settings that are fine.
        let json = r#"{"comicvine_api_key": "key", "default_view": "carousel", "metron_password": "secret", "recent_days": 3}"#;
        fs::write(&path, json).unwrap();
        let (settings, problem) = Settings::load_from(&path);
        let expected =
            Settings { comicvine_api_key: "key".into(), metron_password: "secret".into(), recent_days: 3, ..Default::default() };
        assert_eq!(settings, expected);
        assert!(problem.unwrap().contains("settings.json.bak"));
        assert_eq!(fs::read_to_string(&backup).unwrap(), json);
        assert_eq!(fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);

        // Cut short, so nothing in it can be read.
        fs::write(&path, &json[..40]).unwrap();
        let (settings, problem) = Settings::load_from(&path);
        assert_eq!(settings, Settings::default());
        assert!(problem.is_some());
        assert_eq!(fs::read_to_string(&backup).unwrap(), json[..40]);
    }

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
