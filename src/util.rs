//! Small helpers shared across the app.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use chrono::Locale;

/// Runs work on a background thread, turning a panic into an error. The UI
/// waits for every worker's result, so one must arrive however it ends.
pub fn run_worker<T>(work: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("background operation stopped unexpectedly")))
}

/// Human readable byte size, e.g. `12.4 MB`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Local date and time of a Unix timestamp, in the user's locale format
/// (e.g. `09/10/2026 20:58` for en_GB).
pub fn format_date_time(secs: i64) -> String {
    static FORMAT: OnceLock<(Locale, String)> = OnceLock::new();
    let (locale, format) = FORMAT.get_or_init(|| {
        let locale = user_locale();
        (locale, date_time_format(locale))
    });
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(time) => time.with_timezone(&chrono::Local).format_localized(format, *locale).to_string(),
        None => String::new(),
    }
}

/// A ComicVine date (`2026-11-04`) as e.g. `4 Nov 2026`, with the month
/// in the user's language. Anything else is returned as it is.
pub fn format_day(date: &str) -> String {
    match chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") {
        Ok(day) => day.format_localized("%-d %b %Y", user_locale()).to_string(),
        Err(_) => date.to_owned(),
    }
}

/// A month as e.g. `Jan 2027`, in the user's language.
pub fn format_month(year: i32, month: i32) -> String {
    let day = u32::try_from(month).ok().and_then(|m| chrono::NaiveDate::from_ymd_opt(year, m, 1));
    match day {
        Some(day) => day.format_localized("%b %Y", user_locale()).to_string(),
        None => year.to_string(),
    }
}

/// Today's local date as `YYYY-MM-DD`, comparable with ComicVine's dates.
pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// The locale's date and time formats, with a four-digit year and no seconds.
fn date_time_format(locale: Locale) -> String {
    let date = pure_rust_locales::locale_match!(locale => LC_TIME::D_FMT).replace("%y", "%Y");
    let time = pure_rust_locales::locale_match!(locale => LC_TIME::T_FMT)
        .replace("%T", "%H:%M")
        .replace("%r", "%I:%M %p")
        .replace(":%S", "");
    format!("{date} {time}")
}

/// The locale for dates: `LC_ALL`, `LC_TIME` or `LANG` (as on Unix), else the
/// system's preferred locale, else POSIX.
fn user_locale() -> Locale {
    let from_env = ["LC_ALL", "LC_TIME", "LANG"]
        .into_iter()
        .find_map(|var| std::env::var(var).ok().filter(|v| !v.is_empty()));
    let Some(name) = from_env.or_else(sys_locale::get_locale) else { return Locale::POSIX };
    // `en_GB.UTF-8@euro` or `en-GB` -> `en_GB`
    let name = name.split(['.', '@']).next().unwrap_or_default().replace('-', "_");
    Locale::try_from(name.as_str()).unwrap_or(Locale::POSIX)
}

/// Current time in seconds since the Unix epoch.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Standard per-user directories for this app (data, cache, …).
pub fn project_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "pullbox")
}

/// Moves the library, settings and thumbnails from where they were kept when
/// the app was called Comic Editor, unless the new folders already exist.
pub fn migrate_old_dirs() {
    let (Some(old), Some(new)) = (directories::ProjectDirs::from("", "", "comic-editor"), project_dirs()) else {
        return;
    };
    let pairs = [(old.data_dir(), new.data_dir()), (old.config_dir(), new.config_dir()), (old.cache_dir(), new.cache_dir())];
    for (from, to) in pairs {
        if !from.is_dir() || to.exists() {
            continue;
        }
        if let Some(parent) = to.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::rename(from, to) {
            eprintln!("moving {} to {}: {e}", from.display(), to.display());
        }
    }
}

/// Lower-cased file extension, or an empty string.
pub fn lower_ext(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Compare strings the way a human would: `Issue 2` sorts before `Issue 10`.
pub fn natural_cmp(mut a: &str, mut b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    while let (Some(&x), Some(&y)) = (a.as_bytes().first(), b.as_bytes().first()) {
        let order = if x.is_ascii_digit() && y.is_ascii_digit() {
            // Compare unbounded numbers by magnitude without parsing or allocating.
            let left = take_number(&mut a);
            let right = take_number(&mut b);
            left.len().cmp(&right.len()).then_with(|| left.cmp(right))
        } else if x.is_ascii() && y.is_ascii() {
            a = &a[1..];
            b = &b[1..];
            x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase())
        } else {
            let left = a.chars().next().unwrap();
            let right = b.chars().next().unwrap();
            a = &a[left.len_utf8()..];
            b = &b[right.len_utf8()..];
            left.to_lowercase().cmp(right.to_lowercase())
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

fn take_number<'a>(text: &mut &'a str) -> &'a str {
    let end = text.bytes().position(|c| !c.is_ascii_digit()).unwrap_or(text.len());
    let (digits, rest) = text.split_at(end);
    *text = rest;
    digits.trim_start_matches('0')
}

/// Open the system file manager at `dir`.
pub fn open_in_file_manager(dir: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let program = "xdg-open";

    std::process::Command::new(program).arg(dir).spawn().map(|_| ())
}

/// A command running one of the external tools (`unrar`, `avifenc`).
pub fn tool(name: &str) -> Command {
    Command::new(tool_path(name).unwrap_or_else(|| PathBuf::from(name)))
}

/// Where the external tool `name` is: next to our own binary, as in the
/// AppImage, or else on `PATH`. None if it's in neither.
pub fn tool_path(name: &str) -> Option<PathBuf> {
    let bundled = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(name)));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let on_path = std::env::split_paths(&path).map(|dir| dir.join(name));
    bundled.into_iter().chain(on_path).find(|path| path.is_file())
}

/// Writes a colourful, photo-like JPEG page for tests.
#[cfg(test)]
pub fn write_test_page(path: &Path, width: u32, height: u32) {
    use image::codecs::jpeg::JpegEncoder;
    let page = image::RgbImage::from_fn(width, height, |x, y| {
        let (fx, fy) = (x as f32 / width as f32, y as f32 / height as f32);
        let wave = ((fx * 23.0).sin() * (fy * 17.0).cos() * 0.5 + 0.5) * 255.0;
        image::Rgb([(fx * 255.0) as u8, wave as u8, (fy * 255.0) as u8])
    });
    let file = std::fs::File::create(path).unwrap();
    page.write_with_encoder(JpegEncoder::new_with_quality(file, 95)).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_worker_panics() {
        assert!(run_worker::<()>(|| panic!("interrupted")).is_err());
    }

    #[test]
    fn natural_ordering() {
        assert_eq!(natural_cmp("Ä 02話", "ä 2話"), Ordering::Equal);
        assert_eq!(natural_cmp("a0", "a000"), Ordering::Equal);
        assert_eq!(natural_cmp("9", "1000000000000000000000000000000"), Ordering::Less);
        assert_eq!(natural_cmp("Issue 2", "Issue 10"), Ordering::Less);
        assert_eq!(natural_cmp("issue 002", "Issue 2"), Ordering::Equal);
        assert_eq!(natural_cmp("a", "B"), Ordering::Less);
    }

    #[test]
    fn date_time_formats() {
        assert_eq!(date_time_format(Locale::en_GB), "%d/%m/%Y %H:%M");
        assert_eq!(date_time_format(Locale::en_US), "%m/%d/%Y %I:%M %p");
        assert_eq!(date_time_format(Locale::de_DE), "%d.%m.%Y %H:%M");
    }

    #[test]
    fn bytes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
    }
}
